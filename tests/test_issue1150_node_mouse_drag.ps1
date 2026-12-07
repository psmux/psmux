# Issue #1150: a Node TUI writes ?1000h ?1003h ?1006h, yet a drag in its pane is
# psmux's own text selection and the app sees only the press.
#
# Measured cause: the inbox conhost of Windows 11 passes the mouse mode DECSETs
# on to psmux only when the program writing them already has VT input on
# (ENABLE_VIRTUAL_TERMINAL_INPUT, which Node sets in process.stdin.setRawMode).
# A program that writes them first and calls setRawMode afterwards loses them
# inside conhost, so #{mouse_any_flag} stays 0 and psmux, like tmux, keeps the
# drag for its own selection. The console input mode is the same (0x208) for a
# raw mode Node app with and without a mouse request, so psmux has no signal to
# guess from. OpenConsole (conpty-host) passes the modes through either way.
#
# Real attached client in a console window; a left drag is injected into that
# client's console as MOUSE_EVENT records (mouse_drag_injector.cs). The Node
# probe logs every byte it reads. Checks:
#   1  DECSETs written after setRawMode: mouse_any_flag 1, the app gets press,
#      drag and release, psmux copies nothing
#   2  DECSETs written before setRawMode (the issue's order): recorded as INFO
#      (what happens depends on the console host build)
#   3  set -g mouse-selection off: every drag reaches the app
#   4  a pwsh prompt keeps psmux's drag selection (the drag is copied)
#   5  conpty-host auto, when a signed OpenConsole pair is found: the issue's
#      order works, and a pwsh prompt still selects
#
# Needs node on PATH and a desktop session (the client opens a console window).
# Uses its own -L namespace and PSMUX_DATA_DIR; the clipboard is saved and
# restored. PSMUX_EXE / PSMUX_TEST_BIN select the binary under test.

$ErrorActionPreference = 'Continue'
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } elseif ($env:PSMUX_EXE) { $env:PSMUX_EXE } else { (Get-Command psmux -EA Stop).Source }
$script:Pass = 0; $script:Fail = 0; $script:Skip = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Pass++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Fail++ }
function Write-Skip($m) { Write-Host "  [SKIP] $m" -ForegroundColor DarkYellow; $script:Skip++ }
function Write-Info($m) { Write-Host "  [INFO] $m" -ForegroundColor DarkCyan }

if (-not (Get-Command node -EA SilentlyContinue)) { Write-Host 'SKIP: node not found'; exit 0 }
if ([Environment]::OSVersion.Version.Build -lt 22523) { Write-Host 'SKIP: below build 22523 conhost drops SGR reports to a VT reader (#1089)'; exit 0 }

foreach ($v in 'PSMUX_SESSION', 'PSMUX_PANE', 'TMUX', 'TMUX_PANE', 'PSMUX', 'PSMUX_CONPTY_DIR', 'PSMUX_CONFIG_FILE', 'SHELL') { Remove-Item "env:$v" -EA SilentlyContinue }
$TMP = Join-Path $env:TEMP ('i1150_' + (Get-Random -Maximum 999999))
New-Item -ItemType Directory -Force $TMP | Out-Null
$TMP = (Get-Item $TMP).FullName
$DATA = Join-Path $TMP 'data'; New-Item -ItemType Directory -Force $DATA | Out-Null
$env:PSMUX_DATA_DIR = $DATA
$env:PSMUX_NO_WARM = '1'
Write-Host "binary $PSMUX $((& $PSMUX -V) -join ' '), build $([Environment]::OSVersion.Version.Build), node $(& node -v)"

$csc = 'C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe'
if (-not (Test-Path $csc)) { $csc = Join-Path ([Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()) 'csc.exe' }
$DRAG = Join-Path $TMP 'drag.exe'
& $csc /nologo /optimize /out:$DRAG (Join-Path $PSScriptRoot 'mouse_drag_injector.cs') 2>&1 | Out-Null
if (-not (Test-Path $DRAG)) { Write-Host 'FATAL: could not compile mouse_drag_injector.cs'; exit 1 }

$probe = Join-Path $TMP 'probe.cjs'
@'
// node probe.cjs <log> <order: before|after>: writes the issue's sequence, logs stdin as hex
const fs = require("node:fs");
const log = process.argv[2];
const rawFirst = process.argv[3] === "after";
fs.writeFileSync(log, "");
const body = "\x1b[?1049h\x1b[?25l\x1b[?1000h\x1b[?1003h\x1b[?1006h" + Array.from({ length: 20 }, (_, i) => "probe row " + i + " some words here").join("\r\n");
if (rawFirst) process.stdin.setRawMode(true);
process.stdout.write(body);
if (!rawFirst) process.stdin.setRawMode(true);
process.stdin.on("data", (b) => fs.appendFileSync(log, b.toString("latin1")));
setInterval(() => {}, 1000);
'@ | Set-Content $probe -Encoding ASCII

# Classic conhost window for the client, restored at the end.
$sk = 'HKCU:\Console\%%Startup'
if (-not (Test-Path $sk)) { New-Item -Path $sk -Force | Out-Null }
$oDC = (Get-ItemProperty $sk -EA SilentlyContinue).DelegationConsole
$oDT = (Get-ItemProperty $sk -EA SilentlyContinue).DelegationTerminal
$classic = '{B23D10C0-E52E-411E-9D5B-C09FDF709C7D}'
Set-ItemProperty $sk -Name DelegationConsole -Value $classic
Set-ItemProperty $sk -Name DelegationTerminal -Value $classic
$savedClip = Get-Clipboard -Raw -EA SilentlyContinue

# One attached client, one command in the pane, one injected drag.
# Returns flags, what the app read, and the clipboard after the drag.
function Invoke-Drag([string]$confText, [string]$paneCmd) {
    $ns = 'i1150' + (Get-Random -Maximum 999999)
    $conf = Join-Path $TMP "$ns.conf"; $confText | Set-Content $conf -Encoding ASCII
    $log = Join-Path $TMP "$ns.log"
    $launch = Join-Path $TMP "$ns.cmd"
    @"
@echo off
mode con cols=120 lines=32
set PSMUX_NO_WARM=1
set PSMUX_DATA_DIR=$DATA
"$PSMUX" -L $ns -f "$conf" new-session -s s
"@ | Set-Content $launch -Encoding ASCII
    $L = Start-Process -FilePath $launch -PassThru
    $r = [pscustomobject]@{ Ok = $false; Host = ''; Flags = ''; Got = ''; Clip = '' }
    try {
        for ($i = 0; $i -lt 80; $i++) { & $PSMUX -L $ns has-session -t s 2>$null; if ($LASTEXITCODE -eq 0) { break }; Start-Sleep -Milliseconds 250 }
        # Wait for the shell prompt before typing: PSReadLine drops typeahead sent while it starts.
        for ($i = 0; $i -lt 60; $i++) { if ((& $PSMUX -L $ns capture-pane -p -t s 2>&1 | Out-String) -match 'PS [A-Za-z]:\\') { break }; Start-Sleep -Milliseconds 250 }
        Start-Sleep -Milliseconds 500
        $cli = Get-CimInstance Win32_Process -Filter "ParentProcessId=$($L.Id)" | Where-Object { $_.CommandLine -match "-L $ns " } | Select-Object -First 1
        if (-not $cli) { return $r }
        $r.Host = (& $PSMUX -L $ns display -p -t s '#{conpty_host}' 2>&1 | Out-String).Trim()
        & $PSMUX -L $ns send-keys -t s -l ($paneCmd -replace '<LOG>', $log)
        & $PSMUX -L $ns send-keys -t s Enter
        for ($i = 0; $i -lt 60; $i++) { if ((& $PSMUX -L $ns capture-pane -p -t s 2>&1 | Out-String) -match '(probe row|line) 9 some words') { break }; Start-Sleep -Milliseconds 250 }
        Start-Sleep -Milliseconds 800
        $r.Flags = (& $PSMUX -L $ns display -p -t s '#{mouse_any_flag}' 2>&1 | Out-String).Trim()
        Set-Clipboard -Value 'I1150_CLIPMARK'
        Start-Process -FilePath $DRAG -ArgumentList $cli.ProcessId, 'drag', 10, 5, 40, 9, 6, 40 -WindowStyle Hidden -Wait
        Start-Sleep -Milliseconds 1500
        if (Test-Path $log) { $r.Got = (Get-Content $log -Raw) -replace "`e", '\e' }
        $r.Clip = (Get-Clipboard -Raw) -replace "`r?`n", ' | '
        $r.Ok = $true
        return $r
    } finally {
        & $PSMUX -L $ns kill-server 2>&1 | Out-Null
        Start-Sleep -Milliseconds 800
        if (-not $L.HasExited) { Stop-Process -Id $L.Id -Force -EA SilentlyContinue }
    }
}

$drags = @('\e[<32;16;6M', '\e[<32;41;10M', '\e[<0;41;10m')
function Test-AppGotDrag($r, [string]$label) {
    $missing = @($drags | Where-Object { -not $r.Got.Contains($_) })
    if ($missing.Count -eq 0) { Write-Pass "$label : the app read the drag and the release" }
    else { Write-Fail "$label : the app read [$($r.Got)], missing $($missing -join ' ')" }
    if ($r.Clip -eq 'I1150_CLIPMARK') { Write-Pass "$label : psmux copied nothing" } else { Write-Fail "$label : psmux selection copied [$($r.Clip)]" }
}

$base = "set -g mouse on`n"
$nodeBefore = "node `"$probe`" `"<LOG>`" before"
$nodeAfter = "node `"$probe`" `"<LOG>`" after"
$pwshRows = 'cls; 1..30 | % { "line $_ some words to select across" }'

try {
    Write-Host "`n[1] inbox, DECSETs written after setRawMode" -ForegroundColor Yellow
    $r = Invoke-Drag $base $nodeAfter
    if (-not $r.Ok) { Write-Fail 'client did not start' }
    else {
        if ($r.Flags -eq '1') { Write-Pass "mouse_any_flag 1 on $($r.Host)" } else { Write-Fail "mouse_any_flag [$($r.Flags)] on $($r.Host)" }
        Test-AppGotDrag $r 'after setRawMode'
    }

    Write-Host "`n[2] inbox, DECSETs written before setRawMode (the issue's order)" -ForegroundColor Yellow
    $r = Invoke-Drag $base $nodeBefore
    if (-not $r.Ok) { Write-Fail 'client did not start' }
    else { Write-Info "host $($r.Host), mouse_any_flag $($r.Flags), app read [$($r.Got)], clipboard [$($r.Clip)]" }

    Write-Host "`n[3] inbox, the issue's order, set -g mouse-selection off" -ForegroundColor Yellow
    $r = Invoke-Drag ($base + "set -g mouse-selection off`n") $nodeBefore
    if (-not $r.Ok) { Write-Fail 'client did not start' } else { Test-AppGotDrag $r 'mouse-selection off' }

    Write-Host "`n[4] inbox, pwsh prompt keeps psmux's drag selection" -ForegroundColor Yellow
    $r = Invoke-Drag $base $pwshRows
    if (-not $r.Ok) { Write-Fail 'client did not start' }
    elseif ($r.Clip -match 'some words to select') { Write-Pass "drag copied [$($r.Clip.Substring(0, [Math]::Min(60, $r.Clip.Length)))...]" }
    else { Write-Fail "clipboard after drag [$($r.Clip)]" }

    Write-Host "`n[5] conpty-host auto" -ForegroundColor Yellow
    $auto = $base + "set -s conpty-host auto`n"
    $r = Invoke-Drag $auto $nodeBefore
    if (-not $r.Ok) { Write-Fail 'client did not start' }
    elseif ($r.Host -ne 'openconsole') { Write-Skip "auto found no signed OpenConsole pair here (host $($r.Host))" }
    else {
        if ($r.Flags -eq '1') { Write-Pass 'OpenConsole passes the DECSETs through in the issue''s order: mouse_any_flag 1' } else { Write-Fail "mouse_any_flag [$($r.Flags)] under OpenConsole" }
        Test-AppGotDrag $r 'auto, issue order'
        $r = Invoke-Drag $auto $pwshRows
        if ($r.Clip -match 'some words to select') { Write-Pass 'auto: a pwsh prompt still selects and copies' } else { Write-Fail "auto: pwsh drag clipboard [$($r.Clip)]" }
    }
} finally {
    if ($null -ne $oDC) { Set-ItemProperty $sk -Name DelegationConsole -Value $oDC } else { Remove-ItemProperty $sk -Name DelegationConsole -EA SilentlyContinue }
    if ($null -ne $oDT) { Set-ItemProperty $sk -Name DelegationTerminal -Value $oDT } else { Remove-ItemProperty $sk -Name DelegationTerminal -EA SilentlyContinue }
    if ($savedClip) { Set-Clipboard -Value $savedClip }
    Remove-Item $TMP -Recurse -Force -EA SilentlyContinue
}

Write-Host "`nResults: $($script:Pass) passed, $($script:Fail) failed, $($script:Skip) skipped"
exit $script:Fail
