# Issue #1198: a pane's CSI ? 12 h / CSI ? 12 l reaches the outer terminal.
#
# tmux keeps the pane's blink (MODE_CURSOR_BLINKING, set by DECSCUSR and by
# mode 12, input.c:1949-1951 and :2046-2048 at tag 3.8) and draws the cursor
# with it (tty_update_cursor, tty.c:789-848): with a shape, as the shape's
# blinking or steady code; with none, as the blink on its own; and a pane
# that never used mode 12 leaves the blink to the cursor-style option. psmux
# kept the pane's mode 12 in its parser (for DECRQM) but wrote nothing for it.
# Every expected value was measured from tmux 3.8 under script(1).
#
# Two parts:
#   1. The layout the server sends carries the pane's blink as cursor_blink
#      (dump-state), on OpenConsole (PSMUX_CONPTY_DIR_FOR_TEST, skipped
#      without it) and on the inbox console host.
#   2. What an attached client writes to its terminal, recorded by
#      tests/conptycap.cs in passthrough mode (build 22621 or later, skipped
#      before), with the panes on OpenConsole when it is there.
#
# The inbox console host starts with the blink on and passes mode 12 on only
# when it changes, so its cases begin with CSI ? 12 l. On Windows 10 (build
# 19045) it keeps mode 12, DECSCUSR 0 and RIS to itself, so there only the
# fresh pane is checked on that route and the rest is reported.
#
# Private USERPROFILE, PSMUX_DATA_DIR and config, a -L namespace per case;
# cleanup is `-L <ns> kill-server` and the capture this suite started.
# PSMUX_TEST_BIN or PSMUX_EXE picks the binary (defaults to
# target\release\psmux.exe).

. "$PSScriptRoot\helpers\stop_own_tree.ps1"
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

$TempHome = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_pcb_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $TempHome | Out-Null
$env:USERPROFILE = $TempHome
$env:PSMUX_DATA_DIR = $TempHome
$env:PSMUX_NO_WARM = "1"

$Pwsh = (Get-Command pwsh -EA SilentlyContinue).Source
if (-not $Pwsh) { Write-Fail "pwsh not found"; Remove-Item -Recurse -Force $TempHome -EA SilentlyContinue; exit $script:TestsFailed }
$HasOpenConsole = $ConptyDir -and (Test-Path (Join-Path $ConptyDir 'OpenConsole.exe'))
$Build = [Environment]::OSVersion.Version.Build

# The pane: once the go file exists, writes each step of the payload file
# (steps split by |, \e standing for ESC) 800 ms apart, then marks it done.
$Writer = Join-Path $TempHome 'writer.ps1'
@'
param([string]$In, [string]$Go, [string]$Done)
while (-not (Test-Path -LiteralPath $Go)) { Start-Sleep -Milliseconds 100 }
foreach ($step in ((Get-Content -Raw -LiteralPath $In) -split '\|')) {
    [Console]::Out.Write(($step -replace '\\e', [string][char]27))
    [Console]::Out.Flush()
    Start-Sleep -Milliseconds 800
}
Set-Content -LiteralPath $Done -Value 'done'
Start-Sleep -Seconds 120
'@ | Set-Content -Path $Writer

$script:NS = ""
$script:run = 0
function P { & $PSMUX -L $script:NS @args 2>&1 }

# One whole dump-state reply.
function Dump {
    $portFile = Get-ChildItem $TempHome -Filter "$($script:NS)*.port" -Recurse -EA SilentlyContinue | Select-Object -First 1
    if (-not $portFile) { return '' }
    $port = (Get-Content $portFile.FullName -Raw).Trim()
    $key = (Get-Content ($portFile.FullName -replace '\.port$', '.key') -Raw).Trim()
    $tcp = [System.Net.Sockets.TcpClient]::new("127.0.0.1", [int]$port)
    $tcp.NoDelay = $true
    $stream = $tcp.GetStream(); $stream.ReadTimeout = 3000
    $w = [IO.StreamWriter]::new($stream); $r = [IO.StreamReader]::new($stream)
    $w.Write("AUTH $key`n"); $w.Flush(); $null = $r.ReadLine()
    $w.Write("dump-state`n"); $w.Flush()
    $line = ''
    try { while ($true) { $line = $r.ReadLine(); if ($null -eq $line -or $line.EndsWith('}')) { break } } } catch {}
    $tcp.Close()
    $line
}
# The active pane's shape and blink in the layout: "<shape> <blink>", the
# blink "-" when the layout leaves it out.
function Held {
    $d = Dump
    $shape = if ($d -match '"cursor_shape":(\d+)') { $Matches[1] } else { '?' }
    $blink = if ($d -match '"cursor_blink":(true|false)') { $Matches[1] } else { '-' }
    "$shape $blink"
}

# A session on this route whose pane writes $payload once go is set, with
# this config. Returns the go and done file paths.
function Start-Case($route, $payload, [string[]]$conf = @()) {
    $script:run++
    $script:NS = "pcb$($script:run)_" + [guid]::NewGuid().ToString('N').Substring(0, 6)
    $in = Join-Path $TempHome "payload$($script:run).txt"
    $go = Join-Path $TempHome "go$($script:run).txt"
    $done = Join-Path $TempHome "done$($script:run).txt"
    [IO.File]::WriteAllText($in, $payload)
    $cf = Join-Path $TempHome "conf$($script:run).conf"
    Set-Content -Path $cf -Value ($conf -join "`r`n")
    $env:PSMUX_CONFIG_FILE = $cf
    if ($route -eq 'openconsole') { $env:PSMUX_CONPTY_DIR = $ConptyDir } else { Remove-Item Env:PSMUX_CONPTY_DIR -EA SilentlyContinue }
    P new-session -d -s s -x 100 -y 30 "$Pwsh -NoProfile -File $Writer -In $in -Go $go -Done $done" | Out-Null
    Remove-Item Env:PSMUX_CONPTY_DIR -EA SilentlyContinue
    @{ Go = $go; Done = $done }
}
function Wait-Done($case, $what) {
    $deadline = (Get-Date).AddSeconds(30)
    while (-not (Test-Path $case.Done) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 100 }
    if (-not (Test-Path $case.Done)) { Write-Fail "${what}: the pane never wrote its payload" }
    # The reader thread parses the last write after the pane has made it.
    Start-Sleep -Milliseconds 800
}
function Stop-Case { P kill-server | Out-Null; Start-Sleep -Milliseconds 300 }

# ── 1. The layout ──────────────────────────────────────────────────────────
$routes = @()
if ($HasOpenConsole) { $routes += 'openconsole' } else { Write-Info "PSMUX_CONPTY_DIR_FOR_TEST is not set: the OpenConsole route is skipped" }
$routes += 'inbox'
foreach ($route in $routes) {
    Write-Host "`n=== 1. layout, $route ===" -ForegroundColor Cyan
    $cases = @(
        @('a fresh pane',                    '',                         '255 -'),
        @('CSI ? 12 l',                      '\e[?12l',                  '255 false'),
        @('CSI ? 12 l, CSI ? 12 h',          '\e[?12l|\e[?12h',          '255 true'),
        @('a steady underline, CSI ? 12 h',  '\e[4 q|\e[?12h',           '4 true'),
        @('a blinking block, CSI ? 12 l',    '\e[1 q|\e[?12l',           '1 false'),
        @('CSI ? 12 l, then DECSCUSR 0',     '\e[?12l|\e[0 q',           '0 -'),
        @('a blinking bar, then RIS',        '\e[5 q|\ec',               '5 false')
    )
    foreach ($c in $cases) {
        $case = Start-Case $route $c[1]
        New-Item -ItemType File -Force $case.Go | Out-Null
        Wait-Done $case "$route $($c[0])"
        if ($route -eq 'inbox' -and $Build -lt 22000 -and $c[1]) {
            # The Windows 10 inbox host (build 19045) keeps mode 12,
            # DECSCUSR 0 and RIS to itself and passes only the shapes on.
            Write-Info "${route}: Windows 10 build ${Build}: $($c[0]): $(Held)"
        } else {
            Check "${route}: $($c[0]): shape and blink" (Held) $c[2]
        }
        Stop-Case
    }
}

# ── 2. What the client writes ──────────────────────────────────────────────
Write-Host "`n=== 2. client bytes ===" -ForegroundColor Cyan
$csc = Get-ChildItem "C:\Windows\Microsoft.NET\Framework64\v4*\csc.exe" -EA SilentlyContinue | Select-Object -Last 1
$capExe = Join-Path $TempHome 'conptycap.exe'
if ($csc) { & $csc.FullName /nologo /optimize "/out:$capExe" (Join-Path $PSScriptRoot 'conptycap.cs') 2>&1 | Out-Null }
if ($Build -lt 22621) {
    Write-Info "ConPTY passthrough needs build 22621 or later (this is $Build): the client part is skipped"
} elseif (-not (Test-Path $capExe)) {
    Write-Fail "build tests\conptycap.cs (csc.exe unavailable)"
} else {
    $route = if ($HasOpenConsole) { 'openconsole' } else { 'inbox' }
    # Attach a client inside a passthrough pseudoconsole, let the pane write,
    # detach, and return the client's DECSCUSR and mode 12 writes with the
    # pane's markers (Q1, Q2, ...) between them.
    function Capture($payload, [string[]]$conf = @()) {
        $case = Start-Case $route $payload $conf
        $launch = Join-Path $TempHome "attach$($script:run).cmd"
        @(
            '@echo off',
            'set PSMUX_SESSION=', 'set PSMUX_SESSION_NAME=', 'set PSMUX_PANE=', 'set TMUX=', 'set TMUX_PANE=', 'set PSMUX=',
            "`"$PSMUX`" -L $($script:NS) attach -t s"
        ) | Set-Content -Path $launch -Encoding ASCII
        $out = Join-Path $TempHome "client$($script:run).bin"
        $env:CONPTYCAP_DRAIN_MS = "30000"
        $cap = Start-Process -FilePath $capExe -ArgumentList @($out, "100", "30", "8", $launch) -WindowStyle Minimized -PassThru
        Remove-Item Env:CONPTYCAP_DRAIN_MS
        $attached = $false
        for ($i = 0; $i -lt 100; $i++) {
            if (P list-clients -t s) { $attached = $true; break }
            Start-Sleep -Milliseconds 100
        }
        if (-not $attached) { Write-Fail "the client never attached" }
        Start-Sleep -Milliseconds 1500
        New-Item -ItemType File -Force $case.Go | Out-Null
        Wait-Done $case 'client'
        P detach-client -s s | Out-Null
        if (-not $cap.WaitForExit(40000)) { Stop-OwnTree $cap.Id }
        Stop-Case
        if (-not (Test-Path $out)) { return '' }
        $text = [Text.Encoding]::UTF8.GetString([IO.File]::ReadAllBytes($out))
        $rx = [regex]'Q\d|\x1b\[[0-9]* q|\x1b\[\?12[hl]'
        (@($rx.Matches($text) | ForEach-Object { $_.Value.Replace([string][char]27, '\e') }) -join ' ')
    }
    # The writes between the first marker and the last, in order, the attach
    # and detach writes left out. The markers only bound them: the reader
    # takes a shape from the raw bytes before the parser takes the text, so a
    # frame can carry a step's cursor before its marker.
    function Between($seqs, $from, $to) {
        $i = $seqs.IndexOf($from); $j = $seqs.LastIndexOf($to)
        if ($i -lt 0 -or $j -lt $i) { return "(markers missing) $seqs" }
        $inner = @($seqs.Substring($i, $j - $i + $to.Length) -split ' ' | Where-Object { $_ -notmatch '^Q\d$' })
        if ($inner.Count -eq 0) { '(none)' } else { $inner -join ' ' }
    }

    Write-Host "[1] Mode 12 alone, no shape anywhere (tmux: cnorm, then cvvis)" -ForegroundColor Yellow
    $s = Capture 'Q1|\e[?12lQ2|\e[?12hQ3|Q4'
    Check "$route client: Q1 ?12l Q2 ?12h Q3" (Between $s 'Q1' 'Q4') '\e[?12l \e[?12h'

    Write-Host "[2] Mode 12 after a steady underline (tmux: ESC[4 q, then ESC[3 q)" -ForegroundColor Yellow
    $s = Capture 'Q1|\e[4 qQ2|\e[?12hQ3|Q4'
    Check "$route client: Q1 4q Q2 ?12h Q3" (Between $s 'Q1' 'Q4') '\e[4 q \e[3 q'

    Write-Host "[3] Mode 12 over cursor-style block (tmux: ESC[1 q, then ESC[2 q)" -ForegroundColor Yellow
    $s = Capture 'Q1|\e[?12lQ2|\e[?12hQ3|\e[?12lQ4|Q5' @('set -g cursor-style block')
    Check "$route client: Q1 ?12l Q2 ?12h Q3 ?12l Q4" (Between $s 'Q1' 'Q5') '\e[1 q \e[2 q'
}

Remove-Item -Recurse -Force $TempHome -EA SilentlyContinue
Write-Host "`n=== Results ===" -ForegroundColor Cyan
Write-Host "  Passed: $script:TestsPassed"
Write-Host "  Failed: $script:TestsFailed"
exit $script:TestsFailed
