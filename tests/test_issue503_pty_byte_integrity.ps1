# Issue #503: "Reader thread silently drops/corrupts bytes from the child's PTY
# under sustained streaming output (data loss, not a display bug)"
#
# The report claimed that characters go missing between the child process and
# psmux's reader thread, evidenced by stripping ANSI from a `pipe-pane -o`
# capture of an LLM streaming Thai text and finding codepoints absent.
#
# This suite tests that claim with a deterministic generator instead of an LLM
# stream, and it separates two things the report conflated:
#
#   A. Does psmux lose or corrupt characters under sustained streaming?
#      (Parts 1-4.) Answer must be no: every record must survive byte-exact.
#
#   B. Is the raw PTY byte stream a transcript of the child's writes on Windows?
#      (Part 5.) Answer is no, and that is the platform, not psmux. ConPTY is a
#      terminal emulator that renders on a timer and coalesces frames the child
#      wrote but that were never displayed. Part 5 proves this happens
#      identically with psmux removed from the path entirely, so flattening a
#      pipe-pane capture and diffing it against the child's writes cannot show
#      data loss. This is the flaw in the report's methodology.
#
# tmux parity: tmux tees raw pty data to pipe-pane before parsing
# (window.c, bufferevent_write(wp->pipe_event, new_data, new_size)), which is
# exactly what psmux does. The behaviour is at parity; only the platform differs,
# because a Unix pty is a byte passthrough and ConPTY is not.

$ErrorActionPreference = "Continue"
# psmux writes UTF-8, and PowerShell decodes a native command's output with
# [Console]::OutputEncoding, the console code page (OEM 437 in the runner's
# window), so the non-ASCII text this suite compares must be read as UTF-8.
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
$PSMUX = (Get-Command psmux -EA Stop).Source
$psmuxDir = "$env:USERPROFILE\.psmux"
$SESSION = "issue503"
$SESSION_TUI = "issue503_tui"
$work = "$env:TEMP\psmux503_suite"

$script:TestsPassed = 0
$script:TestsFailed = 0
function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Info($msg) { Write-Host "  [INFO] $msg" -ForegroundColor DarkCyan }

# The exact Thai word the reporter saw corrupted ("ปัจจุบัน" -> "ปัจจุณั").
$REAL  = [char]0x0E1B+[char]0x0E31+[char]0x0E08+[char]0x0E08+[char]0x0E38+[char]0x0E1A+[char]0x0E31+[char]0x0E19+
         [char]0x0E2A+[char]0x0E34+[char]0x0E49+[char]0x0E19+[char]0x0E40+[char]0x0E14+[char]0x0E37+[char]0x0E2D+[char]0x0E19
$DECOY = [char]0x0E17+[char]0x0E31+[char]0x0E22+[char]0x0E22+[char]0x0E38+[char]0x0E17+[char]0x0E31+[char]0x0E22+
         [char]0x0E17+[char]0x0E34+[char]0x0E49+[char]0x0E22+[char]0x0E40+[char]0x0E17+[char]0x0E37+[char]0x0E22+[char]0x0E17

function Normalize($t) {
    # Strip OSC, CSI and other escapes, then line breaks, so that terminal line
    # wrapping does not split a record and read as data loss.
    $t = [regex]::Replace($t, "\x1b\][^\x07\x1b]*(\x07|\x1b\\)", "")
    $t = [regex]::Replace($t, "\x1b\[[0-9;?]*[ -/]*[@-~]", "")
    $t = [regex]::Replace($t, "\x1b[@-Z\\-_]", "")
    return ($t -replace "[\r\n]", "")
}

# A record runs from its LAST opening tag to its closing tag. ConPTY renders on
# a timer, and the Windows 10 inbox one (19041) often paints a line while the
# child is still halfway through writing it, then goes back and paints the
# whole line again: "<S000018>" and four Thai letters, ESC[23X (erase 23
# cells), CR, then "<S000018>" and the full payload. Normalize strips the
# escapes and the CR, so the payload used to read "<prefix><S000018><full>" and
# fail as corrupt. Measured on Windows 10 22H2 with 7 byte writes: 180 such
# records over 172 runs through psmux, and the same split in 10 of 12 runs of a
# bare ConPTY with psmux nowhere in the path; every one of those records was
# byte exact in the pane grid and every capture was valid UTF-8. A payload
# that is wrong in its final paint still fails, as does a record never painted
# whole.
function Get-Records($text) {
    return [regex]::Matches($text, '<S(\d{6})>((?:(?!<S\1>).)*?)</S\1>')
}

function Cleanup {
    foreach ($s in @($SESSION, $SESSION_TUI)) {
        & $PSMUX kill-session -t $s 2>&1 | Out-Null
    }
    Get-Process rawsink -EA SilentlyContinue | Stop-Process -Force -EA SilentlyContinue
    Start-Sleep -Milliseconds 600
    Remove-Item "$psmuxDir\$SESSION.*" -Force -EA SilentlyContinue
    Remove-Item "$psmuxDir\$SESSION_TUI.*" -Force -EA SilentlyContinue
}

# === BUILD HELPERS ===
Write-Host "`n=== Issue #503: PTY byte integrity under sustained streaming ===" -ForegroundColor Cyan
New-Item -ItemType Directory -Force -Path $work | Out-Null
$csc = "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
if (-not (Test-Path $csc)) {
    $csc = Join-Path ([Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()) "csc.exe"
}
$testsDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$GEN  = "$work\streamgen.exe"
$SINK = "$work\rawsink.exe"
$CAP  = "$work\conptycap.exe"
& $csc /nologo /optimize /out:$GEN  "$testsDir\streamgen.cs"  2>&1 | Out-Null
& $csc /nologo /optimize /out:$SINK "$testsDir\rawsink.cs"    2>&1 | Out-Null
& $csc /nologo /optimize /out:$CAP  "$testsDir\conptycap.cs"  2>&1 | Out-Null
if ((Test-Path $GEN) -and (Test-Path $SINK) -and (Test-Path $CAP)) {
    Write-Pass "Test helpers compiled (streamgen, rawsink, conptycap)"
} else {
    Write-Fail "Could not compile test helpers; aborting"
    exit 1
}

# === PART 0: ground truth ===
Write-Host "`n[Part 0] Ground truth: what the child actually writes" -ForegroundColor Yellow
$baseBin = "$work\baseline.bin"
Start-Process -FilePath $GEN -ArgumentList "200","7","0","thai","0" `
    -RedirectStandardOutput $baseBin -RedirectStandardError "$work\baseline.err" -NoNewWindow -Wait
$baseText = [System.Text.Encoding]::UTF8.GetString([System.IO.File]::ReadAllBytes($baseBin))
$baseRecs = Get-Records $baseText
$baseBad = @($baseRecs | Where-Object { $_.Groups[2].Value -ne $REAL }).Count
if ($baseRecs.Count -eq 200 -and $baseBad -eq 0) {
    Write-Pass "Generator emits 200/200 byte-exact records with no terminal in the path"
} else {
    Write-Fail "Generator itself is unsound: records=$($baseRecs.Count)/200 corrupt=$baseBad"
}

# === SESSION SETUP ===
Cleanup
& $PSMUX new-session -d -s $SESSION 2>&1 | Out-Null
Start-Sleep -Seconds 4
& $PSMUX has-session -t $SESSION 2>$null
if ($LASTEXITCODE -ne 0) { Write-Fail "Session creation failed; aborting"; exit 1 }
& $PSMUX set-option -t $SESSION -g history-limit 20000 2>&1 | Out-Null
Write-Pass "Session '$SESSION' created ($((& $PSMUX display-message -t $SESSION -p '#{pane_width}x#{pane_height}' 2>&1)))"

# Runs the generator in the pane with pipe-pane capturing the raw PTY read,
# and returns both the raw capture and the resulting pane grid.
function Invoke-StreamRun {
    param([int]$Records, [int]$Chunk, [string]$Mode = "thai", [string]$Tag = "")

    $raw = "$work\run_${Records}_${Chunk}_${Mode}${Tag}.bin"
    if (Test-Path $raw) { [System.IO.File]::Delete($raw) }

    & $PSMUX pipe-pane -o -t $SESSION "$SINK $raw" 2>&1 | Out-Null
    Start-Sleep -Milliseconds 800
    & $PSMUX send-keys -t $SESSION "& '$GEN' $Records $Chunk 0 $Mode 0" Enter 2>&1 | Out-Null

    $last = -1; $stable = 0
    for ($i = 0; $i -lt 600; $i++) {
        Start-Sleep -Milliseconds 500
        $len = 0
        try { $len = (Get-Item $raw -EA Stop).Length } catch {}
        if ($len -eq $last -and $len -gt 0) { $stable++ } else { $stable = 0 }
        $last = $len
        if ($stable -ge 6) { break }
        # Nothing captured after 30 s: the sink never started. Waiting out the
        # whole 300 s loop would run the suite past the runner's 240 s limit
        # (r24rr-503s3-1 was killed there, idle with no child, during the old
        # Part 5 remeasure); the record checks report the empty capture instead.
        if ($len -eq 0 -and $i -ge 60) { break }
    }
    if (-not (Test-Path $raw)) { [System.IO.File]::WriteAllBytes($raw, [byte[]]@()) }

    $grid = & $PSMUX capture-pane -t $SESSION -p -S - 2>&1 | Out-String
    & $PSMUX pipe-pane -t $SESSION 2>&1 | Out-Null
    Start-Sleep -Milliseconds 800
    Get-Process rawsink -EA SilentlyContinue | Stop-Process -Force -EA SilentlyContinue
    Start-Sleep -Milliseconds 400

    $bytes = [System.IO.File]::ReadAllBytes($raw)
    return @{ Bytes = $bytes; Raw = (Normalize ([System.Text.Encoding]::UTF8.GetString($bytes))); Grid = (Normalize $grid) }
}

function Assert-NoLoss {
    param([string]$Label, $Result, [int]$Records)

    $recs = Get-Records $Result.Raw
    $seen = @{}; $corrupt = @()
    foreach ($m in $recs) {
        $seen[[int]$m.Groups[1].Value] = $true
        if ($m.Groups[2].Value -ne $REAL) { $corrupt += ("#" + $m.Groups[1].Value + "=[" + $m.Groups[2].Value + "]") }
    }
    $missing = @(); for ($i = 0; $i -lt $Records; $i++) { if (-not $seen.ContainsKey($i)) { $missing += $i } }

    $strict = [System.Text.UTF8Encoding]::new($false, $true)
    $utf8ok = $true
    try { $null = $strict.GetString($Result.Bytes) } catch { $utf8ok = $false }

    Write-Info "$Label -> $($Result.Bytes.Length) bytes captured, $($seen.Count)/$Records distinct records"
    if ($missing.Count -eq 0) { Write-Pass "$Label : no records lost ($Records/$Records present)" }
    else { Write-Fail "$Label : $($missing.Count) records LOST, first: $(($missing | Select-Object -First 15) -join ',')" }

    if ($corrupt.Count -eq 0) { Write-Pass "$Label : every payload byte-exact" }
    else { Write-Fail "$Label : $($corrupt.Count) payloads CORRUPT, first: $($corrupt[0])" }

    if ($utf8ok) { Write-Pass "$Label : capture is valid UTF-8 (no split multi-byte sequences)" }
    else { Write-Fail "$Label : capture contains invalid UTF-8" }
}

# === PART 1: sustained streaming, the reported scenario ===
Write-Host "`n[Part 1] Sustained streaming, small writes (the reported scenario)" -ForegroundColor Yellow
$r1 = Invoke-StreamRun -Records 200 -Chunk 7
Assert-NoLoss "200 records / 7-byte writes" $r1 200

# === PART 2: worst case, every multi-byte sequence split across writes ===
Write-Host "`n[Part 2] Byte-at-a-time writes (splits every UTF-8 sequence)" -ForegroundColor Yellow
$r2 = Invoke-StreamRun -Records 800 -Chunk 1
Assert-NoLoss "800 records / 1-byte writes" $r2 800

# === PART 3: the reporter's data volume (418KB) ===
Write-Host "`n[Part 3] Reporter's capture volume (~430KB)" -ForegroundColor Yellow
$r3 = Invoke-StreamRun -Records 6000 -Chunk 3
Assert-NoLoss "6000 records / 3-byte writes" $r3 6000

# === PART 4: what the user actually sees ===
Write-Host "`n[Part 4] Pane grid content (what the user actually sees)" -ForegroundColor Yellow
$gridRecs = Get-Records $r3.Grid
$gridSeen = @{}; $gridBad = 0
foreach ($m in $gridRecs) {
    $gridSeen[[int]$m.Groups[1].Value] = $true
    if ($m.Groups[2].Value -ne $REAL) { $gridBad++ }
}
Write-Info "grid holds $($gridSeen.Count) distinct records (bounded by history-limit)"
if ($gridSeen.Count -ge 1000) { Write-Pass "Pane grid retained a large record set from the stream" }
else { Write-Fail "Pane grid retained only $($gridSeen.Count) records" }
if ($gridBad -eq 0) { Write-Pass "Every record rendered into the grid is byte-exact" }
else { Write-Fail "$gridBad records in the grid have corrupt payloads" }

# === PART 5: the report's methodology, and why it cannot show data loss ===
Write-Host "`n[Part 5] ConPTY coalesces frames: raw stream is not a write transcript" -ForegroundColor Yellow
Write-Info "Child writes each record twice: a decoy frame, CR, then the real frame."
Write-Info "The decoy is never displayed. If the raw stream were a transcript of the"
Write-Info "child's writes, every decoy would appear in it."

$p5Clock = [Diagnostics.Stopwatch]::StartNew()
$P5N = $(if ($env:PSMUX503_P5_RECORDS) { [int]$env:PSMUX503_P5_RECORDS } else { 1000 })

# 5a: literal transcript, no terminal involved
$repaintBase = "$work\repaint_baseline.bin"
Start-Process -FilePath $GEN -ArgumentList "$P5N","7","0","repaint","0" `
    -RedirectStandardOutput $repaintBase -RedirectStandardError "$work\repaint.err" -NoNewWindow -Wait
$rbText = Normalize ([System.Text.Encoding]::UTF8.GetString([System.IO.File]::ReadAllBytes($repaintBase)))
$baseDecoys = ([regex]::Matches($rbText, [regex]::Escape($DECOY))).Count
if ($baseDecoys -eq $P5N) { Write-Pass "Child genuinely writes $P5N decoy frames (no terminal in path)" }
else { Write-Fail "Expected $P5N decoy frames from the child, got $baseDecoys" }

function Count-Decoys($text) { return ([regex]::Matches($text, [regex]::Escape($DECOY))).Count }

# 5b: through psmux
$r5 = Invoke-StreamRun -Records $P5N -Chunk 7 -Mode "repaint" -Tag "_p1"
$psmuxDecoys = Count-Decoys $r5.Raw
$psmuxGridDecoys = Count-Decoys $r5.Grid
$r5Recs = Get-Records $r5.Raw
$r5Seen = @{}; foreach ($m in $r5Recs) { $r5Seen[[int]$m.Groups[1].Value] = $true }
Write-Info "through psmux: $psmuxDecoys of $P5N decoy frames survived into the raw stream"
if ($psmuxDecoys -lt ($P5N / 10)) {
    Write-Pass "ConPTY discarded $(($P5N - $psmuxDecoys)) of $P5N frames the child wrote, before psmux could read them"
} else {
    Write-Fail "Expected heavy frame coalescing, but $psmuxDecoys decoys survived"
}
if ($r5Seen.Count -eq $P5N) { Write-Pass "All $P5N records still present despite frame coalescing" }
else {
    $r5Missing = @(0..($P5N - 1) | Where-Object { -not $r5Seen.ContainsKey($_) })
    Write-Fail "Only $($r5Seen.Count)/$P5N records present, missing: $(($r5Missing | Select-Object -First 15) -join ',')"
}
if ($psmuxGridDecoys -eq 0) { Write-Pass "No decoy frame is visible in the pane grid (display is correct)" }
else { Write-Fail "$psmuxGridDecoys decoy frames leaked into the visible grid" }

# 5c: the control, psmux removed from the path entirely.
#
# What this arm guards: the decoys that reach the raw stream are the ones
# ConPTY chose to paint, and psmux must pass every one of them on. A psmux
# that deleted painted frames from its raw path but kept the final ones would
# still show every record and a correct grid; only this arm sees it. Tested
# with such a build (r25-503, 2026-12-10: the decoy text cut out of the tee):
# psmux 0 against bare 26 and 20, a FAIL every time. A build that drops whole
# chunks instead is caught by the record checks above (Parts 1 to 3 and 5b).
# How fast psmux reads does not matter: a pane reader slowed by 20, 100 or
# even 500 ms per read kept as many decoys as bare ConPTY, because ConPTY
# picks the frames it paints on its own render timer.
#
# How noisy the counts are: in one VM, nine interleaved rounds of 500 records
# gave master 4 to 15, the pre round 24 build 6 to 12 and bare ConPTY 3 to 12
# survivors, and eight rounds of 1000 records gave 11 to 31, 9 to 32 and
# 9 to 41, the spread growing with host load. Medians of three such small
# counts failed sweeps on noise alone (psmux 6, bare 10 in r24final2, where
# the same binaries' A/B put psmux AHEAD of bare).
#
# So judge pooled totals: run at least $minPairs pairs (psmux, bare) of $P5N
# records, more until bare ConPTY has kept $minBare frames, and pass when
# psmux's total is at least $ratio of bare's. No honest run in the A/B data
# comes near that line, while a frame eating psmux keeps none.$env:CONPTYCAP_DRAIN_MS = "60000"
$minBare = 20; $minPairs = 2; $ratio = 0.25; $maxPairs = 4
$pList = @(); $cList = @(); $verdict = $null
for ($pair = 1; $pair -le $maxPairs; $pair++) {
    if ($pair -gt 1) {
        $rx = Invoke-StreamRun -Records $P5N -Chunk 7 -Mode "repaint" -Tag "_p$pair"
        $pList += Count-Decoys $rx.Raw
    } else { $pList += $psmuxDecoys }
    $ctrlBin = "$work\conpty_control_p$pair.bin"
    if (Test-Path $ctrlBin) { [System.IO.File]::Delete($ctrlBin) }
    & $CAP $ctrlBin 120 30 0 $GEN $P5N 7 0 repaint 3000 2>&1 | Out-Null
    if (-not (Test-Path $ctrlBin)) { $verdict = 'noharness'; break }
    $ctrlText = Normalize ([System.Text.Encoding]::UTF8.GetString([System.IO.File]::ReadAllBytes($ctrlBin)))
    $cList += Count-Decoys $ctrlText
    if ($pair -eq 1) {
        $ctrlSeen = @{}; foreach ($m in (Get-Records $ctrlText)) { $ctrlSeen[[int]$m.Groups[1].Value] = $true }
        Write-Info "bare ConPTY, no psmux: $($cList[-1]) of $P5N decoy frames survived, $($ctrlSeen.Count)/$P5N records present"
    }
    $pSum = ($pList | Measure-Object -Sum).Sum; $cSum = ($cList | Measure-Object -Sum).Sum
    if ($pair -ge $minPairs -and $cSum -ge $minBare) { $verdict = $(if ($pSum -ge $ratio * $cSum) { 'pass' } else { 'fail' }); break }
}
Write-Info "decoy survivors per pair: psmux $($pList -join ', ') | bare $($cList -join ', '); Part 5 took $([int]$p5Clock.Elapsed.TotalSeconds) s"
switch ($verdict) {
    'pass' { Write-Pass "psmux keeps frame survival in line with bare ConPTY (psmux $pSum, bare $cSum over $($pList.Count) pairs): the loss is the platform's" }
    'fail' { Write-Fail "psmux let far fewer frames through ($pSum) than bare ConPTY ($cSum) over $($pList.Count) pairs; psmux's raw output path is dropping frames ConPTY painted" }
    'noharness' { Write-Fail "ConPTY control harness produced no capture" }
    default { Write-Info "bare ConPTY kept only $cSum frames over $maxPairs pairs, too few to compare against; not judged" }
}

# === PART 6: TCP server path ===
Write-Host "`n[Part 6] TCP server command path" -ForegroundColor Yellow
$port = (Get-Content "$psmuxDir\$SESSION.port" -Raw).Trim()
$key  = (Get-Content "$psmuxDir\$SESSION.key" -Raw).Trim()
try {
    $tcp = [System.Net.Sockets.TcpClient]::new("127.0.0.1", [int]$port)
    $tcp.NoDelay = $true
    $stream = $tcp.GetStream()
    $writer = [System.IO.StreamWriter]::new($stream)
    $reader = [System.IO.StreamReader]::new($stream)
    $writer.Write("AUTH $key`n"); $writer.Flush()
    $auth = $reader.ReadLine()
    if ($auth -eq "OK") {
        Write-Pass "TCP AUTH accepted"
        $marker = "TCPMARK_" + $REAL
        $writer.Write("send-keys -t $SESSION `"echo $marker`" Enter`n"); $writer.Flush()
        $stream.ReadTimeout = 10000
        try { $null = $reader.ReadLine() } catch {}
        Start-Sleep -Seconds 2
        $capTcp = & $PSMUX capture-pane -t $SESSION -p 2>&1 | Out-String
        if ($capTcp -match ("TCPMARK_" + [regex]::Escape($REAL))) {
            Write-Pass "Thai text sent over the TCP path renders byte-exact in the pane"
        } else {
            Write-Fail "Thai marker sent over TCP did not render correctly"
        }
    } else {
        Write-Fail "TCP AUTH failed: $auth"
    }
    $tcp.Close()
} catch {
    Write-Fail "TCP path error: $($_.Exception.Message)"
}

# === PART 7: Win32 TUI visual verification ===
Write-Host "`n[Part 7] Win32 TUI visual verification (real attached window)" -ForegroundColor Yellow
$proc = Start-Process -FilePath $PSMUX -ArgumentList "new-session","-s",$SESSION_TUI -PassThru
Start-Sleep -Seconds 5
& $PSMUX has-session -t $SESSION_TUI 2>$null
if ($LASTEXITCODE -eq 0) {
    Write-Pass "TUI: attached session is live"

    & $PSMUX send-keys -t $SESSION_TUI "& '$GEN' 300 5 0 thai 0" Enter 2>&1 | Out-Null
    Start-Sleep -Seconds 12
    $tuiGrid = Normalize (& $PSMUX capture-pane -t $SESSION_TUI -p -S - 2>&1 | Out-String)
    $tuiRecs = Get-Records $tuiGrid
    $tuiBad = @($tuiRecs | Where-Object { $_.Groups[2].Value -ne $REAL }).Count
    if ($tuiRecs.Count -gt 0 -and $tuiBad -eq 0) {
        Write-Pass "TUI: $($tuiRecs.Count) streamed records rendered byte-exact in a real window"
    } else {
        Write-Fail "TUI: $tuiBad of $($tuiRecs.Count) rendered records are corrupt"
    }

    & $PSMUX split-window -v -t $SESSION_TUI 2>&1 | Out-Null
    Start-Sleep -Milliseconds 1200
    $panes = (& $PSMUX display-message -t $SESSION_TUI -p '#{window_panes}' 2>&1).Trim()
    if ($panes -eq "2") { Write-Pass "TUI: split-window produced 2 panes (renderer still healthy)" }
    else { Write-Fail "TUI: expected 2 panes, got $panes" }
} else {
    Write-Fail "TUI: attached session did not start"
}
try { Stop-Process -Id $proc.Id -Force -EA SilentlyContinue } catch {}

# === TEARDOWN ===
Cleanup
Remove-Item $work -Recurse -Force -EA SilentlyContinue

Write-Host "`n=== Results ===" -ForegroundColor Cyan
Write-Host "  Passed: $($script:TestsPassed)" -ForegroundColor Green
Write-Host "  Failed: $($script:TestsFailed)" -ForegroundColor $(if ($script:TestsFailed -gt 0) { "Red" } else { "Green" })
exit $script:TestsFailed
