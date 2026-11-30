# Issue #1089 follow-up (PR #1090): on Windows 10 the wheel over `more`
# neither advances it nor enters copy mode.
#
# psmux turns a wheel notch down over `more.com` into three Enters, the key
# `more` advances one line on, and a notch up into copy mode. Since #1089
# (84e31b5b), below build 22523 the wheel first asks whether the pane's
# program reads the mouse as console records: ENABLE_MOUSE_INPUT on, line
# input and echo off. `more` turns line input and echo off to read single
# keys and leaves the inherited ENABLE_MOUSE_INPUT on (it waits in 0x01F0 on
# 19045), so it was taken for a record reader and got every notch as a mouse
# record, which it ignores. Measured on 19045 at 24824b22: 5 notches down
# left Line 1 on top, against Line 16 at 3976a5f5, the commit before.
#
# Each case attaches a real client in a conhost window and writes real mouse
# records into the client's console (what a physical mouse produces):
#   more, wheel down   5 notches advance it 15 lines, and no copy mode
#   more, wheel up     1 notch enters copy mode
#   record reader      native_mouse_child still gets 3 notches as 3 wheel
#                      records (#1089 is kept)
# It expects the same on every build: on 22523 and above the record reader
# check is off, so these passed there already.
#
# Every psmux call uses its own random -L namespace and PSMUX_DATA_DIR.

$ErrorActionPreference = "Continue"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } elseif ($env:PSMUX_EXE) { $env:PSMUX_EXE } else { (Get-Command psmux -EA Stop).Source }
$Tests = Split-Path -Parent $MyInvocation.MyCommand.Path
$rand  = Get-Random -Maximum 999999

$ownDataDir = $false
if (-not $env:PSMUX_DATA_DIR) {
    $env:PSMUX_DATA_DIR = Join-Path $env:TEMP "psmux_more_wheel_$rand"
    New-Item -ItemType Directory -Force $env:PSMUX_DATA_DIR | Out-Null
    $ownDataDir = $true
}
$dd = $env:PSMUX_DATA_DIR
$savedConpty = $env:PSMUX_CONPTY_DIR
Remove-Item Env:PSMUX_CONPTY_DIR -EA SilentlyContinue

$script:TestsPassed = 0
$script:TestsFailed = 0
function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }

$csc = "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
if (-not (Test-Path $csc)) { $csc = Join-Path ([Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()) "csc.exe" }
$nat   = Join-Path $dd "native_mouse_child.exe"
$wheel = Join-Path $dd "mouse_injector.exe"
& $csc /nologo /out:$nat   (Join-Path $Tests "native_mouse_child.cs") | Out-Null
& $csc /nologo /out:$wheel (Join-Path $Tests "mouse_injector.cs") | Out-Null
$natLog = Join-Path $env:TEMP "psmux_native_mouse.txt"
$content = Join-Path $dd "pager_input.txt"
1..500 | ForEach-Object { "Line $_ of the pager input" } | Set-Content $content -Encoding UTF8
Write-Host "build $([Environment]::OSVersion.Version.Build), $((& $PSMUX -V) -join ' ')"

# Start a session whose pane runs $cmd, attach a client in a conhost window,
# run $act with the client's PID and the namespace, and return what $act
# returned, with the reader's log lines and #{pane_in_mode} afterwards.
function Run-Case([string[]]$cmd, [scriptblock]$act) {
    $ns = "morew$rand$(Get-Random -Maximum 9999)"
    Remove-Item $natLog -Force -EA SilentlyContinue
    & $PSMUX -L $ns new-session -d -s w -x 100 -y 30 @cmd | Out-Null
    Start-Sleep -Seconds 3
    & $PSMUX -L $ns set -g mouse on | Out-Null
    $proc = Start-Process -FilePath "$env:WINDIR\System32\conhost.exe" -ArgumentList "`"$PSMUX`"","-L",$ns,"attach","-t","w" -PassThru
    try {
        Start-Sleep -Seconds 4
        $c = Get-CimInstance Win32_Process -Filter "ParentProcessId=$($proc.Id)" | Where-Object { $_.Name -eq 'psmux.exe' } | Select-Object -First 1
        if (-not $c) { return $null }
        $out = & $act ([int]$c.ProcessId) $ns
        $mode = ((& $PSMUX -L $ns display-message -p -t w '#{pane_in_mode}') -join '').Trim()
        $log = if (Test-Path $natLog) { @(Get-Content $natLog) } else { @() }
        return [pscustomobject]@{ Out = $out; Log = $log; InMode = $mode }
    } finally {
        & $PSMUX -L $ns kill-server 2>&1 | Out-Null
        Start-Sleep -Milliseconds 800
        if (-not $proc.HasExited) { Stop-Process -Id $proc.Id -Force -EA SilentlyContinue }
    }
}

# The number of the first "Line N" on the pane's screen, or 0.
function Get-TopLine([string]$ns) {
    $text = (& $PSMUX -L $ns capture-pane -t w -p 2>$null) -join "`n"
    $m = [regex]::Match($text, 'Line (\d+) of the pager input')
    if ($m.Success) { [int]$m.Groups[1].Value } else { 0 }
}

# Starts `more` on the input from the pwsh prompt and waits for its first page.
function Start-More([string]$ns) {
    & $PSMUX -L $ns send-keys -t w "Get-Content '$content' | more" Enter | Out-Null
    $deadline = (Get-Date).AddSeconds(15)
    do { Start-Sleep -Milliseconds 300 } while ((Get-TopLine $ns) -ne 1 -and (Get-Date) -lt $deadline)
    # `more` sets its console mode once it waits for a key; its page is drawn
    # just before that.
    Start-Sleep -Seconds 1
}

Write-Host "`n[1] more: 5 notches down advance it 15 lines" -ForegroundColor Yellow
$r = Run-Case @('pwsh', '-NoProfile') {
    param($id, $ns)
    Start-More $ns
    $before = Get-TopLine $ns
    for ($i = 0; $i -lt 5; $i++) { & $wheel $id down 1 20 8 | Out-Null; Start-Sleep -Milliseconds 300 }
    $deadline = (Get-Date).AddSeconds(5)
    do { Start-Sleep -Milliseconds 300; $after = Get-TopLine $ns } while ($after -lt 16 -and (Get-Date) -lt $deadline)
    [pscustomobject]@{ Before = $before; After = $after }
}
if ($null -eq $r) { Write-Fail "client did not start" }
else {
    if ($r.Out.Before -eq 1 -and $r.Out.After -eq 16) { Write-Pass "Line $($r.Out.Before) -> Line $($r.Out.After) on top" }
    else { Write-Fail "Line $($r.Out.Before) -> Line $($r.Out.After) on top (expected 1 -> 16)" }
    if ($r.InMode -eq '0') { Write-Pass "the pane did not enter copy mode" }
    else { Write-Fail "the pane entered copy mode (pane_in_mode=$($r.InMode))" }
}

Write-Host "`n[2] more: a notch up enters copy mode" -ForegroundColor Yellow
$r = Run-Case @('pwsh', '-NoProfile') {
    param($id, $ns)
    Start-More $ns
    & $wheel $id up 1 20 8 | Out-Null
    $deadline = (Get-Date).AddSeconds(5)
    do { Start-Sleep -Milliseconds 300; $m = ((& $PSMUX -L $ns display-message -p -t w '#{pane_in_mode}') -join '').Trim() } while ($m -ne '1' -and (Get-Date) -lt $deadline)
}
if ($null -eq $r) { Write-Fail "client did not start" }
elseif ($r.InMode -eq '1') { Write-Pass "the notch up over more entered copy mode" }
else { Write-Fail "the notch up over more did not enter copy mode (pane_in_mode=$($r.InMode))" }

Write-Host "`n[3] record reader: 3 notches are still 3 wheel records" -ForegroundColor Yellow
$r = Run-Case @($nat) {
    param($id)
    for ($i = 0; $i -lt 3; $i++) { & $wheel $id up 1 20 8 | Out-Null; Start-Sleep -Milliseconds 500 }
    Start-Sleep -Seconds 1
}
if ($null -eq $r) { Write-Fail "client did not start" }
else {
    $w = @($r.Log | Where-Object { $_ -match '^MOUSE .*flags=0x4 wheel=\d' })
    if ($w.Count -eq 3) { Write-Pass "3 notches -> $($w.Count) wheel records" }
    else { Write-Fail "3 notches -> $($w.Count) wheel records" }
    if ($r.InMode -eq '0') { Write-Pass "the pane did not enter copy mode" }
    else { Write-Fail "the wheel was taken for copy mode (pane_in_mode=$($r.InMode))" }
}

if ($savedConpty) { $env:PSMUX_CONPTY_DIR = $savedConpty }
if ($ownDataDir) { Remove-Item $dd -Recurse -Force -EA SilentlyContinue }
Write-Host "`n=== Results ===" -ForegroundColor Cyan
Write-Host "  Passed: $($script:TestsPassed)"
Write-Host "  Failed: $($script:TestsFailed)"
exit $script:TestsFailed
