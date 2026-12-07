# test_issue1156_send_keys_ctrlc_once.ps1
#
# Issue #1156: `send-keys C-c` delivered TWO SIGINTs to a cooked console
# program (python signal handler printed "SIGINT #1" and "SIGINT #2"), while
# `send-keys -l <0x03>` delivered one.  A Ctrl+C typed into an attached
# client did the same.  Programs that treat the second Ctrl+C as "force quit"
# died.  tmux parity: one 0x03 byte, one SIGINT.
#
# Counters: a .NET Console.CancelKeyPress counter compiled here (always), the
# reporter's python script (when python is installed) and a node counter
# (when node is installed).  Each prints "SIGINT #<n>" per signal.  Every
# check presses Ctrl+C several times and requires a delta of exactly 1 per
# press.  It also checks Ctrl+C still interrupts what it must: a pwsh cmdlet
# (Start-Sleep) and `ping -t` under cmd.
#
# Needs a real interactive desktop console (the attached client legs inject
# keys with WriteConsoleInput).  Runs in a unique -L namespace with its own
# PSMUX_DATA_DIR; it only ever kills the server of that namespace and the
# client PIDs it started.

param(
    [string]$Bin = $env:PSMUX_TEST_BIN,
    [int]$Presses = 5
)

$ErrorActionPreference = 'Continue'
if (-not $Bin) { $Bin = (Get-Command psmux -ErrorAction Stop).Source }
$PSMUX = $Bin
Write-Host "binary: $PSMUX ($(& $PSMUX -V))"

$script:Pass = 0; $script:Fail = 0; $script:Skip = 0
function P($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Pass++ }
function F($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Fail++ }
function S($m) { Write-Host "  [SKIP] $m" -ForegroundColor Yellow; $script:Skip++ }

$NS = 'i1156_' + [guid]::NewGuid().ToString('N').Substring(0, 8)
$work = Join-Path $env:TEMP "psmux_i1156_$NS"
New-Item -ItemType Directory -Force $work | Out-Null
$env:PSMUX_DATA_DIR = Join-Path $work 'data'
New-Item -ItemType Directory -Force $env:PSMUX_DATA_DIR | Out-Null
Remove-Item Env:SHELL -ErrorAction SilentlyContinue

# ---- helpers built for this run -------------------------------------------
$csc = Join-Path ([Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()) 'csc.exe'
if (-not (Test-Path $csc)) { $csc = 'C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe' }
Set-Content -Path "$work\sigcount.cs" -Encoding ascii -Value @'
using System; using System.Threading;
class P {
  static int n;
  static void Main() {
    Console.CancelKeyPress += (s, e) => { e.Cancel = true; int k = Interlocked.Increment(ref n); Console.WriteLine("SIGINT #" + k); };
    Console.WriteLine("READY");
    while (true) Thread.Sleep(100);
  }
}
'@
& $csc /nologo /optimize /out:"$work\sigcount.exe" "$work\sigcount.cs" | Out-Null
& $csc /nologo /optimize /out:"$work\injector.exe" "$PSScriptRoot\injector.cs" | Out-Null
if (-not (Test-Path "$work\sigcount.exe")) { F "compile sigcount.exe"; exit 1 }
$haveInjector = Test-Path "$work\injector.exe"

Set-Content -Path "$work\count.py" -Encoding ascii -Value @'
import signal, time
n = 0
def on_sigint(*_):
    global n
    n += 1
    print(f"SIGINT #{n}", flush=True)
signal.signal(signal.SIGINT, on_sigint)
print("READY", flush=True)
while True:
    time.sleep(0.1)
'@
Set-Content -Path "$work\count.js" -Encoding ascii -Value @'
let n = 0;
process.on('SIGINT', () => { n++; console.log('SIGINT #' + n); });
console.log('READY');
setInterval(() => {}, 100);
'@
$py = $null
$pyCmd = Get-Command python.exe -ErrorAction SilentlyContinue
if ($pyCmd -and $pyCmd.Source -notmatch 'WindowsApps') { $py = $pyCmd.Source }
$node = (Get-Command node.exe -ErrorAction SilentlyContinue).Source

function Px { & $PSMUX -L $NS @args }
function Get-Count([string]$s) {
    $txt = (Px capture-pane -p -t $s -S -2000 2>&1 | Out-String)
    $m = [regex]::Matches($txt, 'SIGINT #(\d+)')
    if ($m.Count -eq 0) { return 0 }
    ($m | ForEach-Object { [int]$_.Groups[1].Value } | Measure-Object -Maximum).Maximum
}
function Wait-Text([string]$s, [string]$re, [int]$sec = 20) {
    $dl = (Get-Date).AddSeconds($sec)
    while ((Get-Date) -lt $dl) {
        if ((Px capture-pane -p -t $s 2>&1 | Out-String) -match $re) { return $true }
        Start-Sleep -Milliseconds 250
    }
    $false
}
function Wait-Count([string]$s, [int]$atLeast, [int]$ms = 3000) {
    $dl = (Get-Date).AddMilliseconds($ms)
    do { $c = Get-Count $s; if ($c -ge $atLeast) { break }; Start-Sleep -Milliseconds 100 } while ((Get-Date) -lt $dl)
    $c
}

$script:idx = 0
function Test-OnePerPress {
    param([string]$Label, [string[]]$Cmd, [string]$Typed, [ValidateSet('C-c', 'lit3', 'kbd')] [string]$Mode, [switch]$Attach, [switch]$Latch)
    $s = 's' + (++$script:idx)
    if ($Cmd) { Px new-session -d -s $s -x 120 -y 40 -c $work -- @Cmd }
    else {
        Px new-session -d -s $s -x 120 -y 40 -c $work
        Start-Sleep -Seconds 3
        Px send-keys -t $s $Typed Enter
    }
    $client = $null
    try {
        if ($Attach) {
            $client = Start-Process -FilePath $PSMUX -ArgumentList '-L', $NS, 'attach', '-t', $s -PassThru
            Start-Sleep -Seconds 3
        }
        if (-not (Wait-Text $s 'READY')) { F "$Label : counter never printed READY"; return }
        if ($Latch) { Px send-keys -t $s C-b; Start-Sleep -Milliseconds 300 }
        Start-Sleep -Milliseconds 500
        $deltas = @()
        for ($i = 1; $i -le $Presses; $i++) {
            $before = Get-Count $s
            switch ($Mode) {
                'C-c' { Px send-keys -t $s C-c }
                'lit3' { Px send-keys -t $s -l ([string][char]3) }
                'kbd' { & "$work\injector.exe" $client.Id '^c' | Out-Null }
            }
            # Let a second, late signal show up before reading the count.
            $null = Wait-Count $s ($before + 1)
            Start-Sleep -Milliseconds 700
            $deltas += ((Get-Count $s) - $before)
        }
        $bad = @($deltas | Where-Object { $_ -ne 1 })
        if ($bad.Count -eq 0) { P "$Label : one SIGINT per press ($($deltas -join ','))" }
        else {
            F "$Label : SIGINTs per press were $($deltas -join ',') (want 1 each)"
            Px capture-pane -p -t $s | Where-Object { $_.Trim() } | Select-Object -Last 6 | ForEach-Object { Write-Host "      | $_" -ForegroundColor DarkYellow }
        }
    } finally {
        if ($client) { & taskkill.exe /PID $client.Id /T /F 2>&1 | Out-Null }
        Px kill-session -t $s 2>&1 | Out-Null
    }
}

try {
    Write-Host "`n=== one Ctrl+C, one SIGINT ===" -ForegroundColor Cyan
    $cs = "$work\sigcount.exe"
    Test-OnePerPress -Label '.NET counter, send-keys C-c' -Cmd @($cs) -Mode 'C-c'
    Test-OnePerPress -Label '.NET counter, send-keys -l 0x03' -Cmd @($cs) -Mode 'lit3'
    Test-OnePerPress -Label '.NET counter under pwsh, send-keys C-c' -Typed "& '$cs'" -Mode 'C-c'
    Test-OnePerPress -Label '.NET counter under cmd, send-keys C-c' -Cmd @('cmd.exe', '/k', $cs) -Mode 'C-c'
    Test-OnePerPress -Label '.NET counter, win32 input latched, send-keys C-c' -Cmd @($cs) -Mode 'C-c' -Latch
    if ($haveInjector) {
        Test-OnePerPress -Label '.NET counter, attached client keyboard Ctrl+C' -Cmd @($cs) -Mode 'kbd' -Attach
    } else { S 'injector did not compile: attached keyboard leg' }
    if ($py) {
        Test-OnePerPress -Label 'python (reporter script), send-keys C-c' -Cmd @($py, 'count.py') -Mode 'C-c'
        Test-OnePerPress -Label 'python, send-keys -l 0x03' -Cmd @($py, 'count.py') -Mode 'lit3'
        if ($haveInjector) { Test-OnePerPress -Label 'python, attached client keyboard Ctrl+C' -Cmd @($py, 'count.py') -Mode 'kbd' -Attach }
    } else { S 'python not installed: reporter script legs' }
    if ($node) {
        Test-OnePerPress -Label 'node, send-keys C-c' -Cmd @($node, 'count.js') -Mode 'C-c'
    } else { S 'node not installed: node leg' }

    Write-Host "`n=== Ctrl+C still interrupts ===" -ForegroundColor Cyan
    # pwsh cmdlet: Start-Sleep must be cancelled and the prompt come back.
    $s = 'sleep'
    Px new-session -d -s $s -x 120 -y 40 -c $work
    Start-Sleep -Seconds 3
    Px send-keys -t $s 'Start-Sleep 120; Write-Output NOT_CANCELLED' Enter
    Start-Sleep -Seconds 2
    Px send-keys -t $s C-c
    Start-Sleep -Seconds 2
    Px send-keys -t $s 'Write-Output AFTER_$(1+1)' Enter
    if (Wait-Text $s 'AFTER_2' 8) {
        $t = (Px capture-pane -p -t $s | Out-String)
        # The echoed command line holds the word too; only an OUTPUT line counts.
        if ($t -match '(?m)^NOT_CANCELLED\s*$') { F 'pwsh Start-Sleep: the rest of the line ran, Ctrl+C did not cancel it' }
        else { P 'pwsh Start-Sleep cancelled by send-keys C-c, prompt back' }
    } else { F 'pwsh Start-Sleep: prompt never came back after send-keys C-c' }
    Px kill-session -t $s 2>&1 | Out-Null

    # cmd + ping -t: the ping must stop.
    $s = 'ping'
    Px new-session -d -s $s -x 120 -y 40 -c $work -- cmd.exe
    Start-Sleep -Seconds 2
    Px send-keys -t $s 'ping -t 127.0.0.1' Enter
    if (Wait-Text $s 'Reply from|bytes=' 10) {
        Px send-keys -t $s C-c
        if (Wait-Text $s 'Control-C|Ping statistics' 6) { P 'cmd ping -t stopped by send-keys C-c' }
        else { F 'cmd ping -t still running after send-keys C-c' }
    } else { S 'ping produced no reply lines' }
    Px kill-session -t $s 2>&1 | Out-Null
} finally {
    Px kill-server 2>&1 | Out-Null
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}

Write-Host "`n=== Results: $script:Pass passed, $script:Fail failed, $script:Skip skipped ===" -ForegroundColor Cyan
exit $script:Fail
