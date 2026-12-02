# Issue #1139: "Over SSH, SGR mouse reports that arrive in two pieces get
# typed into the pane as text (e.g. `5;73;39M`), sometimes with a stray Escape"
#
# HARNESS. A real loopback SSH login (Windows OpenSSH server on this machine,
# key auth for the current user) attaches the psmux client under test, so its
# stdin is the sshd session's ConPTY exactly as in the report. A python
# sender writes the bytes down `ssh -tt` with exact pauses between them, and a
# python key logger in the pane prints every character it receives, so
# capture-pane shows what the pane application got. Plain keys `a` to `f`
# separate the cases.
#
# Cases (pause = 150 ms):
#   a..b  ESC[<35;73;39M in one write          -> nothing typed (control)
#   b..c  ESC, pause, [<35;74;39M              -> no report text typed
#   c..d  ESC[<3, pause, 5;75;39M              -> recorded only: the sshd
#         session's conhost drops ESC[<3 before psmux can read it
#   d..e  ESC[, pause, <35;76;39M              -> nothing typed
#   With `escape-time 300` the b..c case loses its Escape as well.
#
# Mouse modes: with no pane asking for all motion the client must leave the
# outer terminal in button tracking (1002), and in all motion tracking (1003)
# while a pane has DECSET 1003 on, as tmux does.
#
# TUI: a visible local attach in its own window is driven by send-keys and
# checked with list-clients and capture-pane, so the frame field this fix adds
# is exercised on the local render path too.
#
# Isolation: every psmux call uses its own -L namespace and PSMUX_DATA_DIR.
# Only processes this script started are stopped, by PID.

$ErrorActionPreference = "Continue"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$PSMUX = if ($env:PSMUX_EXE) { $env:PSMUX_EXE }
         elseif (Test-Path "$PSScriptRoot\..\target\release\psmux.exe") { (Resolve-Path "$PSScriptRoot\..\target\release\psmux.exe").Path }
         else { (Get-Command psmux -EA Stop).Source }

$rand = Get-Random -Maximum 999999
$NS   = "i1139_$rand"
$S    = "k"
$work = Join-Path $env:TEMP "psmux_i1139_$rand"
New-Item -ItemType Directory -Force $work | Out-Null
$data = Join-Path $work "data"
New-Item -ItemType Directory -Force $data | Out-Null
$env:PSMUX_DATA_DIR = $data

$script:TestsPassed = 0
$script:TestsFailed = 0
$script:TestsSkipped = 0
function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Skip($msg) { Write-Host "  [SKIP] $msg" -ForegroundColor Yellow; $script:TestsSkipped++ }
function Write-Info($msg) { Write-Host "  [INFO] $msg" -ForegroundColor DarkGray }

$script:StartedPids = @()
function Finish {
    foreach ($p in $script:StartedPids) { try { Stop-Process -Id $p -Force -EA SilentlyContinue } catch {} }
    & $PSMUX -L $NS kill-server 2>&1 | Out-Null
    Start-Sleep -Milliseconds 500
    Remove-Item $work -Recurse -Force -EA SilentlyContinue
    Write-Host "`n=== Results ===" -ForegroundColor Cyan
    Write-Host "  Passed:  $($script:TestsPassed)"
    Write-Host "  Failed:  $($script:TestsFailed)"
    Write-Host "  Skipped: $($script:TestsSkipped)"
    exit $(if ($script:TestsFailed -gt 0) { 1 } else { 0 })
}

Write-Host "=== Issue #1139: split SGR mouse reports over SSH ===" -ForegroundColor Cyan
Write-Host "  binary: $PSMUX"

# ── Preconditions ────────────────────────────────────────────────────────
$python = (Get-Command python -EA SilentlyContinue).Source
$sshd = Get-Service sshd -EA SilentlyContinue
$sshOk = $false
if ($sshd -and $sshd.Status -eq 'Running') {
    $probe = ssh -o BatchMode=yes -o ConnectTimeout=5 localhost 'echo i1139ok' 2>$null
    $sshOk = ($probe -match 'i1139ok')
}
if (-not $python -or -not $sshOk) {
    Write-Skip "needs python and a loopback OpenSSH login with key auth (python=$([bool]$python) ssh=$sshOk)"
    Finish
}

@'
import msvcrt
print("ready", flush=True)
buf = ""
while True:
    ch = msvcrt.getwch()
    buf += ch
    print(repr(ch), end=" ", flush=True)
    if buf.endswith("QQ"):
        break
'@ | Set-Content -Encoding ascii (Join-Path $work "keylog.py")

@'
import subprocess, sys, time
gap = float(sys.argv[1]); remote = sys.argv[2]; outp = sys.argv[3]
p = subprocess.Popen(['ssh', '-tt', '-o', 'BatchMode=yes', 'localhost', remote],
                     stdin=subprocess.PIPE, stdout=open(outp, 'wb'), stderr=subprocess.DEVNULL)
def w(b):
    p.stdin.write(b); p.stdin.flush()
def sl(s):
    t = time.perf_counter() + s
    while time.perf_counter() < t: pass
time.sleep(5)
w(b'a'); sl(0.4); w(b'\x1b[<35;73;39M')
sl(0.4); w(b'b'); sl(0.4); w(b'\x1b'); sl(gap); w(b'[<35;74;39M')
sl(0.4); w(b'c'); sl(0.4); w(b'\x1b[<3'); sl(gap); w(b'5;75;39M')
sl(0.4); w(b'd'); sl(0.4); w(b'\x1b['); sl(gap); w(b'<35;76;39M')
sl(0.4); w(b'e'); sl(0.4); w(b'f'); sl(1.5)
p.stdin.close()
try:
    p.wait(15)
except Exception:
    p.kill()
'@ | Set-Content -Encoding ascii (Join-Path $work "sender.py")

# xterm semantics of the mouse modes in a byte stream: the last of 1000/1002/
# 1003 set wins, and resetting the current one turns tracking off.
function Get-FinalMouseMode([byte[]]$bytes) {
    $s = [System.Text.Encoding]::ASCII.GetString($bytes)
    $mode = 0
    foreach ($m in [regex]::Matches($s, "\x1b\[\?([0-9;]+)([hl])")) {
        foreach ($n in $m.Groups[1].Value.Split(';')) {
            if ($n -in '1000', '1002', '1003') {
                if ($m.Groups[2].Value -eq 'h') { $mode = [int]$n }
                elseif ($mode -eq [int]$n) { $mode = 0 }
            }
        }
    }
    return $mode
}

function Invoke-Round([string]$tag, [string]$paneCmd, [string]$escTime) {
    & $PSMUX -L $NS kill-session -t $S 2>&1 | Out-Null
    & $PSMUX -L $NS new-session -d -s $S -x 200 -y 30 $paneCmd 2>&1 | Out-Null
    if ($escTime) { & $PSMUX -L $NS set-option -g escape-time $escTime 2>&1 | Out-Null }
    Start-Sleep -Milliseconds 1500
    $out = Join-Path $work "out_$tag.bin"
    $remote = "`$env:PSMUX_SSH_DEBUG='1'; `$env:PSMUX_DATA_DIR='$data'; & '$PSMUX' -L $NS attach -t $S"
    & $python (Join-Path $work "sender.py") 0.15 $remote $out
    Start-Sleep -Milliseconds 500
    $cap = (& $PSMUX -L $NS capture-pane -p -J -t $S) -join ' '
    $seg = @{}
    foreach ($pair in @('ab', 'bc', 'cd', 'de')) {
        $x = $pair[0]; $y = $pair[1]
        $seg[$pair] = if ($cap -match "'$x' (.*?)'$y'") { $Matches[1].Trim() } else { $null }
    }
    $bytes = if (Test-Path $out) { [IO.File]::ReadAllBytes($out) } else { [byte[]]@() }
    return @{ cap = $cap; seg = $seg; mode = (Get-FinalMouseMode $bytes) }
}

$keylogCmd = "python $(Join-Path $work 'keylog.py')"

# ── Part A: default escape-time ──────────────────────────────────────────
Write-Host "`n[A] default escape-time, 150 ms pauses" -ForegroundColor Cyan
$r = Invoke-Round "default" $keylogCmd $null
Write-Info "pane received: $($r.cap)"
if ($null -eq $r.seg['de']) {
    Write-Fail "markers missing from the pane, the SSH attach did not deliver input"
} else {
    if ($r.seg['ab'] -eq '') { Write-Pass "whole report: nothing typed" } else { Write-Fail "whole report typed: $($r.seg['ab'])" }
    if ($r.seg['bc'] -notmatch "'<'|'M'|';'") { Write-Pass "report split after ESC: no report text typed ($($r.seg['bc']))" }
    else { Write-Fail "report split after ESC typed text: $($r.seg['bc'])" }
    if ($r.seg['de'] -eq '') { Write-Pass "report split after ESC[: nothing typed" } else { Write-Fail "report split after ESC[ typed: $($r.seg['de'])" }
    Write-Info "report split after ESC[<3 (conhost drops the prefix, not decodable): $($r.seg['cd'])"
}
if ($r.mode -eq 1002) { Write-Pass "outer terminal left in button tracking (1002) with no pane wanting motion" }
else { Write-Fail "outer terminal mouse mode is $($r.mode), expected 1002" }

# ── Part B: escape-time raised for a slow link ───────────────────────────
Write-Host "`n[B] escape-time 300 (above the old 50 ms SSH ceiling)" -ForegroundColor Cyan
$r = Invoke-Round "esc300" $keylogCmd "300"
Write-Info "pane received: $($r.cap)"
if ($null -eq $r.seg['bc']) { Write-Fail "markers missing from the pane" }
elseif ($r.seg['bc'] -eq '') { Write-Pass "report split after ESC: no Escape and no text with escape-time 300" }
else { Write-Fail "report split after ESC with escape-time 300 gave: $($r.seg['bc'])" }
& $PSMUX -L $NS set-option -g escape-time 10 2>&1 | Out-Null

# ── Part C: a pane that asks for all motion gets 1003 ────────────────────
Write-Host "`n[C] pane with DECSET 1003 on" -ForegroundColor Cyan
# A console program that turns ENABLE_MOUSE_INPUT on: conhost publishes that
# to psmux as ?1003;1006h, the way a Windows TUI asks for the mouse.
@'
import ctypes, sys, time
k = ctypes.windll.kernel32
k.SetConsoleMode(k.GetStdHandle(-10), 0x0008 | 0x0010 | 0x0080)
sys.stdout.write("\x1b[?1003h\x1b[?1006h"); sys.stdout.flush()
print("motion", flush=True)
time.sleep(120)
'@ | Set-Content -Encoding ascii (Join-Path $work "motion.py")
$motionCmd = "python $(Join-Path $work 'motion.py')"
& $PSMUX -L $NS kill-session -t $S 2>&1 | Out-Null
& $PSMUX -L $NS new-session -d -s $S -x 200 -y 30 $motionCmd 2>&1 | Out-Null
Start-Sleep -Milliseconds 2500
$all = (& $PSMUX -L $NS display-message -p -t $S '#{mouse_all_flag}') -join ''
Write-Info "pane mouse_all_flag=$all"
$out = Join-Path $work "out_motion.bin"
$remote = "`$env:PSMUX_DATA_DIR='$data'; & '$PSMUX' -L $NS attach -t $S"
& $python (Join-Path $work "sender.py") 0.15 $remote $out
$mode = Get-FinalMouseMode ([IO.File]::ReadAllBytes($out))
if ($all -ne '1') { Write-Skip "pane did not get DECSET 1003 through ConPTY here (mouse_all_flag=$all)" }
elseif ($mode -eq 1003) { Write-Pass "outer terminal switched to all motion (1003) for the pane that wants it" }
else { Write-Fail "outer terminal mouse mode is $mode with a 1003 pane, expected 1003" }

# ── Part D: TUI, visible local attach ────────────────────────────────────
Write-Host "`n[D] visible local attach" -ForegroundColor Cyan
& $PSMUX -L $NS kill-session -t $S 2>&1 | Out-Null
& $PSMUX -L $NS new-session -d -s $S -x 120 -y 30 $keylogCmd 2>&1 | Out-Null
Start-Sleep -Milliseconds 1500
# An explicit conhost window: a plain Start-Process of a console program can
# be handed to Windows Terminal by default terminal delegation, and this suite
# must not open a tab in the terminal that may host the caller.
$proc = Start-Process -FilePath "$env:WINDIR\System32\conhost.exe" -ArgumentList @("`"$PSMUX`"", '-L', $NS, 'attach', '-t', $S) -PassThru
$script:StartedPids += $proc.Id
$attached = $false
for ($i = 0; $i -lt 20; $i++) {
    Start-Sleep -Milliseconds 500
    $cl = (& $PSMUX -L $NS list-clients 2>$null) -join "`n"
    if ($cl -match $S) { $attached = $true; break }
}
if ($attached) { Write-Pass "local client attached in its own window" } else { Write-Fail "local client did not attach" }
& $PSMUX -L $NS send-keys -t $S -l 'xyz' 2>&1 | Out-Null
Start-Sleep -Milliseconds 800
$cap = (& $PSMUX -L $NS capture-pane -p -J -t $S) -join ' '
if ($cap -match "'x' 'y' 'z'") { Write-Pass "keys reach the pane with the client attached" } else { Write-Fail "pane shows: $cap" }
if (-not $proc.HasExited) { Write-Pass "local client still running after frames with the new field" } else { Write-Fail "local client exited" }

Finish
