#!/usr/bin/env pwsh
# test_issue1175_pane_options.ps1
#
# Issue #1175 follow up: Claude Code's teammate backend runs
#   set-option -p -t %N window-style bg=default,fg=blue
#   set-option -p -t %N pane-border-style fg=blue
#   set-option -p -t %N pane-active-border-style fg=blue
#   set-option -p -t %N pane-border-format "#[fg=blue,bold] #{pane_title} #[default]"
# and psmux refused all four ("pane-scoped option ... is not supported"), so
# teammate panes lost their colours and labels.
#
# tmux (options-table.c) gives these OPTIONS_TABLE_WINDOW|OPTIONS_TABLE_PANE
# scope, together with window-active-style, pane-border-lines and
# pane-border-status. A pane's own value wins over its window's and the
# global one when the pane is drawn (tty.c tty_style_changed for the content
# styles, window-border.c for the border style and format).
#
# Layers:
#   A. CLI: set -p / show -p / -pv / -pA / -pvA / set -pu / -pa / -po / bad values.
#   B. Visual: the attached client's raw output under a real pseudoconsole
#      (tests\conpty_host_0xE.cs) carries the pane's own colours and label,
#      and they go away again after set -pu.
#
# Everything runs on its own -L namespace; only that namespace is killed.

$ErrorActionPreference = 'Continue'
. "$PSScriptRoot\isolated_config.ps1"
$PSMUX = (Get-Command psmux -EA Stop).Source
$NS = "t1175po$(Get-Random -Maximum 99999)"
$S = "po"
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
& $PSMUX -L $NS split-window -h -t $S
Start-Sleep -Milliseconds 600
$ids = (P list-panes -t $S -F '#{pane_id}') -split "`r?`n" | Where-Object { $_ }
$P0 = $ids[0]; $P1 = $ids[1]
Write-Host "panes: $P0 $P1"

Write-Host "`n=== A. CLI: pane scope for tmux's window|pane drawing options ===" -ForegroundColor Cyan
# The exact four commands Claude Code 2.1.341/2.1.346 send for a teammate pane.
foreach ($c in @(
        @('window-style', 'bg=default,fg=blue'),
        @('pane-border-style', 'fg=blue'),
        @('pane-active-border-style', 'fg=blue'),
        @('pane-border-format', '#[fg=blue,bold] #{pane_title} #[default]'))) {
    $out = P set-option -p -t $P1 $c[0] $c[1]
    $rc = $LASTEXITCODE
    if ($rc -eq 0 -and -not $out.Trim()) { Write-Pass "claude: set-option -p $($c[0]) accepted" }
    else { Write-Fail "claude: set-option -p $($c[0]) rc=$rc out='$($out.Trim())'" }
    Check "claude: show -pv $($c[0])" (P show-options -pv -t $P1 $c[0]) $c[1]
}
foreach ($o in 'window-style', 'pane-border-style', 'pane-active-border-style', 'pane-border-format') {
    & $PSMUX -L $NS set-option -pu -t $P1 $o
}

$cases = @(
    @('window-style', 'bg=colour52'),
    @('window-active-style', 'bg=colour53'),
    @('pane-border-style', 'fg=colour201'),
    @('pane-active-border-style', 'fg=colour202'),
    @('pane-border-format', 'LBL #{pane_index}'),
    @('pane-border-lines', 'double'),
    @('pane-border-status', 'bottom'))
foreach ($c in $cases) {
    $n = $c[0]; $v = $c[1]
    $out = P set -p -t $P0 $n $v
    if ($LASTEXITCODE -eq 0 -and -not $out.Trim()) { Write-Pass "set -p $n $v" } else { Write-Fail "set -p $n $v rc=$LASTEXITCODE '$($out.Trim())'" }
    Check "show -pv $n" (P show -pv -t $P0 $n) $v
    Check "other pane does not own $n" (P show -pv -t $P1 $n) ''
}
$listing = P show -p -t $P0
foreach ($c in $cases) {
    if ($listing -match "(?m)^$([regex]::Escape($c[0])) ") { Write-Pass "show -p lists $($c[0])" } else { Write-Fail "show -p lacks $($c[0]): $listing" }
}
# -A marks the inherited value with '*' for a name the pane does not own.
& $PSMUX -L $NS set -g pane-border-style fg=colour33
Check "show -pA on a pane without its own value" (P show -pA -t $P1 pane-border-style) 'pane-border-style* fg=colour33'
Check "show -pvA inherited" (P show -pvA -t $P1 pane-border-style) 'fg=colour33'
Check "show -pvA own value wins" (P show -pvA -t $P0 pane-border-style) 'fg=colour201'
$alist = P show -pA -t $P1
if ($alist -match '(?m)^window-style\* ' -or $alist -match '(?m)^pane-border-style\* ') { Write-Pass "show -pA lists inherited drawing options" } else { Write-Fail "show -pA missing inherited drawing options: $alist" }
& $PSMUX -L $NS set -gu pane-border-style
# -a appends to the pane's own style the way tmux does (with a comma).
& $PSMUX -L $NS set -p -t $P1 window-style bg=red
& $PSMUX -L $NS set -pa -t $P1 window-style ,fg=blue
Check "set -pa window-style" (P show -pv -t $P1 window-style) 'bg=red,,fg=blue'
$out = P set -po -t $P1 window-style bg=green
if ($LASTEXITCODE -ne 0 -and $out -match 'already set') { Write-Pass "set -po on an owned option: already set" } else { Write-Fail "set -po rc=$LASTEXITCODE '$($out.Trim())'" }
$out = P set -p -t $P1 pane-border-lines bogus
if ($LASTEXITCODE -ne 0) { Write-Pass "bad pane-border-lines refused ($($out.Trim()))" } else { Write-Fail "bad pane-border-lines accepted" }
$out = P set -p -t $P1 pane-border-status sideways
if ($LASTEXITCODE -ne 0) { Write-Pass "bad pane-border-status refused ($($out.Trim()))" } else { Write-Fail "bad pane-border-status accepted" }
& $PSMUX -L $NS set -pu -t $P1 window-style
Check "set -pu removes the pane's value" (P show -pv -t $P1 window-style) ''
foreach ($c in $cases) { & $PSMUX -L $NS set -pu -t $P0 $c[0] }
Check "all unset: show -p empty" (P show -p -t $P0) ''

Write-Host "`n=== B. Visual: attached client draws the pane's own styles ===" -ForegroundColor Cyan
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
    & $PSMUX -L $NS set -g pane-border-status top
    & $PSMUX -L $NS select-pane -t $P1
    $needles = [ordered]@{
        "$P0 window-style bg colour52"            = '48;5;52'
        "$P1 window-active-style bg colour53"     = '48;5;53'
        "$P0 pane-border-style fg colour201"      = '38;5;201'
        "$P1 pane-active-border-style fg colour202" = '38;5;202'
        "$P0 pane-border-format label"            = 'OWNLABEL-ZERO'
    }
    $before = Get-AttachedOutput
    if ($before.Length -gt 200) { Write-Pass "capture works ($($before.Length) bytes before)" } else { Write-Fail "capture empty before ($($before.Length) bytes)" }
    foreach ($k in $needles.Keys) { if ($before.Contains($needles[$k])) { Write-Fail "baseline already has $($needles[$k]) ($k)" } }
    & $PSMUX -L $NS set -p -t $P0 window-style bg=colour52
    & $PSMUX -L $NS set -p -t $P1 window-active-style bg=colour53
    & $PSMUX -L $NS set -p -t $P0 pane-border-style fg=colour201
    & $PSMUX -L $NS set -p -t $P1 pane-active-border-style fg=colour202
    & $PSMUX -L $NS set -p -t $P0 pane-border-format 'OWNLABEL-ZERO'
    $after = Get-AttachedOutput
    foreach ($k in $needles.Keys) {
        if ($after.Contains($needles[$k])) { Write-Pass "drawn: $k ($($needles[$k]))" } else { Write-Fail "not drawn: $k ($($needles[$k]))" }
    }
    $p1label = $after -match 'OWNLABEL-ONE'
    if (-not $p1label) { Write-Pass "the other pane keeps the global label" } else { Write-Fail "pane label leaked to the other pane" }
    foreach ($o in 'window-style', 'pane-border-style', 'pane-border-format') { & $PSMUX -L $NS set -pu -t $P0 $o }
    foreach ($o in 'window-active-style', 'pane-active-border-style') { & $PSMUX -L $NS set -pu -t $P1 $o }
    $unset = Get-AttachedOutput
    foreach ($k in $needles.Keys) {
        if (-not $unset.Contains($needles[$k])) { Write-Pass "gone after set -pu: $k" } else { Write-Fail "still drawn after set -pu: $k" }
    }
    Remove-Item $BIN, $CTRL, "$BIN.log", "$BIN.pid" -Force -EA SilentlyContinue
}

& $PSMUX -L $NS kill-server 2>&1 | Out-Null
Remove-PsmuxIsolatedConfig
Write-Host "`nResults: $($script:TestsPassed) passed, $($script:TestsFailed) failed"
if ($script:TestsFailed -gt 0) { exit 1 } else { exit 0 }
