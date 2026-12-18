# Discussion #1188: Ctrl+/ through a real attached client with extended keys.
#
# The report: with extended-keys on, extended-keys-format csi-u and a pane
# program that wrote CSI > 4 ; 2 m, a real Ctrl+/ reached the pane as the
# legacy 0x1F in 3.4.0.  tmux (input-keys.c input_key) writes every modified
# key without a builtin sequence in the extended form in mode 2, so Ctrl+/ is
# CSI 47;5u (csi-u) or CSI 27;5;47~ (xterm).  In mode 1 (extended-keys always
# with no request, or a 4;1 request) input_key_mode1 keeps C-/ as its vt10x
# byte, 0x1F, and with the mode off it is 0x1F too.
#
# Each case starts an attached client in its own conhost, whose pane is a VT
# reader that writes the request (when the case has one) and logs every byte
# it reads.  Real KEY_EVENT records go into the client's console: Ctrl+/ in
# the three shapes a host can produce (character 0x1F, no character, and '/'),
# each between letter markers, before and after an Up latched the pane ConPTY.
# send-keys C-/ is checked in the same pane as well.
#
# Every runtime check uses its own -L namespace and PSMUX_DATA_DIR; every
# process this script starts is stopped by PID.  Set PSMUX_SERVER_MODE=shared
# before running it for the shared server.

$ErrorActionPreference = "Continue"
$PSMUX = if ($env:PSMUX_TEST_EXE) { $env:PSMUX_TEST_EXE } else { (Get-Command psmux -EA Stop).Source }
$EXE_NAME = [IO.Path]::GetFileName($PSMUX)
$NS = "t1188_$PID"
$TMP = Join-Path $env:TEMP "psmux_t1188_$PID"
New-Item -ItemType Directory -Force $TMP | Out-Null
if (-not $env:PSMUX_DATA_DIR) { $env:PSMUX_DATA_DIR = Join-Path $TMP "data" }
New-Item -ItemType Directory -Force $env:PSMUX_DATA_DIR | Out-Null
$env:PSMUX_RUN_NOPAUSE = "1"
$env:USERPROFILE = Join-Path $TMP "home"
New-Item -ItemType Directory -Force $env:USERPROFILE | Out-Null

$script:Pass = 0
$script:Fail = 0
$script:Skip = 0
$script:Started = @()
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Pass++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Fail++ }
function Write-Skip($m) { Write-Host "  [SKIP] $m" -ForegroundColor DarkYellow; $script:Skip++ }

$csc = "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
if (-not (Test-Path $csc)) { $csc = Join-Path ([Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()) "csc.exe" }
$REC = Join-Path $TMP "rec1188.exe"
$INJECT = Join-Path $TMP "inject1188.exe"
& $csc /nologo /platform:x64 /out:$REC "$PSScriptRoot\rec860.cs" 2>&1 | Out-Null
& $csc /nologo /platform:x64 /out:$INJECT "$PSScriptRoot\recbatch860.cs" 2>&1 | Out-Null
if (-not (Test-Path $REC) -or -not (Test-Path $INJECT)) { Write-Host "could not build the C# helpers" -ForegroundColor Red; exit 1 }

function Kill-Ns { & $PSMUX -L $NS kill-server 2>&1 | Out-Null; Start-Sleep -Milliseconds 400 }
function Stream($log) {
    $b = @()
    foreach ($l in (Get-Content $log -EA SilentlyContinue)) {
        if ($l -match '^BYTES .*hex=\[ ([0-9A-Fa-f ]+) \]') { $b += ($Matches[1].Trim() -split '\s+') }
    }
    ($b -join ' ').ToUpper()
}
function Hex([string]$s) { (([Text.Encoding]::ASCII.GetBytes($s) | ForEach-Object { '{0:X2}' -f $_ }) -join ' ') }
function Conf($name, $text) { $p = Join-Path $TMP "$name.conf"; $text | Set-Content $p -Encoding ASCII; $p }
# The bytes between marker byte $a and marker byte $b in the stream.
function Between($s, $a, $b) {
    if ($s -match "(?:^| )$a (.*?) ?$b(?: |$)") { return $Matches[1].Trim() }
    if ($s -match "(?:^| )$a $b(?: |$)") { return '' }
    '<markers missing>'
}

function Start-Attached($sess, $conf, $pane) {
    $cmd = Join-Path $TMP "launch_$sess.cmd"
    @"
@echo off
set PSMUX_SESSION_NAME=
set PSMUX_SESSION=
set PSMUX_PANE=
set TMUX=
set TMUX_PANE=
set PSMUX=
set PSMUX_DATA_DIR=$($env:PSMUX_DATA_DIR)
"$PSMUX" -L $NS -f "$conf" new-session -s $sess -x 100 -y 30 -- $pane
"@ | Set-Content $cmd -Encoding ASCII
    $h = Start-Process conhost.exe -ArgumentList "cmd /c `"$cmd`"" -PassThru
    $script:Started += $h.Id
    $c = $null
    for ($i = 0; $i -lt 60 -and -not $c; $i++) {
        Start-Sleep -Milliseconds 250
        $c = Get-CimInstance Win32_Process -Filter "Name='$EXE_NAME'" |
            Where-Object { $_.CommandLine -match "-L $NS " -and $_.CommandLine -match "new-session -s $sess " } |
            Select-Object -ExpandProperty ProcessId -First 1
    }
    if ($c) { $script:Started += $c }
    @{ host = $h.Id; client = $c }
}
function Stop-Attached($a) {
    Kill-Ns
    foreach ($p in @($a.client, $a.host)) { if ($p) { Stop-Process -Id $p -Force -EA SilentlyContinue } }
}
function Wait-Pump($cpid, $log, $pattern) {
    for ($t = 0; $t -lt 10; $t++) {
        & $INJECT $cpid "g:30.30.0" | Out-Null
        Start-Sleep -Milliseconds 600
        if ((Get-Content $log -EA SilentlyContinue) -match $pattern) { return $true }
    }
    $false
}

$E = [char]27
$CSIU = Hex "$E[47;5u"
$XT = Hex "$E[27;5;47~"
$cases = @(
    @{ n = 'on_csiu_42';     conf = "set -g extended-keys on`nset -g extended-keys-format csi-u";     emit = '\e[>4;2m'; want = $CSIU; tmux = 'CSI 47;5u' },
    @{ n = 'on_csiu_noask';  conf = "set -g extended-keys on`nset -g extended-keys-format csi-u";     emit = '';         want = '1F';  tmux = '0x1F (mode 0)' },
    @{ n = 'always_csiu';    conf = "set -g extended-keys always`nset -g extended-keys-format csi-u"; emit = '';         want = '1F';  tmux = '0x1F (mode 1)' },
    @{ n = 'always_csiu_42'; conf = "set -g extended-keys always`nset -g extended-keys-format csi-u"; emit = '\e[>4;2m'; want = $CSIU; tmux = 'CSI 47;5u' },
    @{ n = 'on_xterm_42';    conf = "set -g extended-keys on";                                         emit = '\e[>4;2m'; want = $XT;   tmux = 'CSI 27;5;47~' },
    @{ n = 'off_42';         conf = "set -g extended-keys off";                                        emit = '\e[>4;2m'; want = '1F';  tmux = '0x1F (request ignored)' }
)
# Ctrl+/ record shapes (VK_OEM_2 = BF, left Ctrl = 8): character 0x1F, no
# character, and '/'.  Markers are the letters a..h (61..68), which no CSI form here contains.
$shapes = [ordered]@{ 'ch=1F' = 'g:BF.1F.8'; 'ch=00' = 'g:BF.0.8'; 'ch=2F' = 'g:BF.2F.8' }
$keys = @("g:41.61.0", "sleep:250", $shapes['ch=1F'], "sleep:250", "g:42.62.0", "sleep:250",
    "g:26.0.100", "sleep:250", "g:43.63.0", "sleep:250",
    $shapes['ch=1F'], "sleep:250", "g:44.64.0", "sleep:250",
    $shapes['ch=00'], "sleep:250", "g:45.65.0", "sleep:250",
    $shapes['ch=2F'], "sleep:250", "g:46.66.0", "sleep:500")

Write-Host "`n=== Discussion #1188: Ctrl+/ with extended keys (server mode: $(if ($env:PSMUX_SERVER_MODE) { $env:PSMUX_SERVER_MODE } else { 'default' })) ===" -ForegroundColor Cyan
& $PSMUX -V
try {
foreach ($c in $cases) {
    Write-Host "`n[$($c.n)] want $($c.want)  (tmux: $($c.tmux))" -ForegroundColor Yellow
    $conf = Conf $c.n $c.conf
    $log = Join-Path $TMP "$($c.n).txt"
    $pane = "`"$REC`" vt `"$log`""
    if ($c.emit) { $pane += " `"$($c.emit)`"" }
    $a = Start-Attached $c.n $conf $pane
    if (-not $a.client -or -not (Wait-Pump $a.client $log 'hex=\[ 30 \]')) {
        Write-Skip "$($c.n): attached client did not start or never read input"
        Stop-Attached $a
        continue
    }
    $km = (& $PSMUX -L $NS display-message -t $c.n -p '#{pane_key_mode}' 2>&1 | Out-String).Trim()
    Write-Host "    pane_key_mode: $km"
    & $INJECT $a.client @keys | Out-Null
    Start-Sleep -Milliseconds 1200
    $s = Stream $log
    Write-Host "    stream: $s"
    $upl = Between $s '62' '63'
    $got = [ordered]@{
        'real Ctrl+/ ch=1F, before Up' = (Between $s '61' '62')
        'real Ctrl+/ ch=1F, latched'   = (Between $s '63' '64')
        'real Ctrl+/ ch=00, latched'   = (Between $s '64' '65')
        'real Ctrl+/ ch=2F, latched'   = (Between $s '65' '66')
    }
    if ($upl -ne '1B 5B 41') { Write-Host "    (Up gave [$upl])" }
    foreach ($k in $got.Keys) {
        if ($got[$k] -eq $c.want) { Write-Pass "$($c.n): $k -> [$($got[$k])]" }
        else { Write-Fail "$($c.n): $k got [$($got[$k])] want [$($c.want)]" }
    }
    # send-keys in the same pane, between markers.
    & $PSMUX -L $NS send-keys -t $c.n g 2>&1 | Out-Null
    & $PSMUX -L $NS send-keys -t $c.n C-/ 2>&1 | Out-Null
    & $PSMUX -L $NS send-keys -t $c.n h 2>&1 | Out-Null
    Start-Sleep -Milliseconds 800
    $sk = Between (Stream $log) '67' '68'
    if ($sk -eq $c.want) { Write-Pass "$($c.n): send-keys C-/ -> [$sk]" } else { Write-Fail "$($c.n): send-keys C-/ got [$sk] want [$($c.want)]" }
    Stop-Attached $a
}
} finally {
    Kill-Ns
    foreach ($p in $script:Started) { if ($p) { Stop-Process -Id $p -Force -EA SilentlyContinue } }
}

Write-Host "`nPASS: $($script:Pass)  FAIL: $($script:Fail)  SKIP: $($script:Skip)"
if ($script:Fail -gt 0) { exit 1 }
exit 0
