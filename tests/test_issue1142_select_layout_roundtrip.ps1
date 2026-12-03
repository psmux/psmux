# Issue #1142: `select-layout` did not reproduce a layout string psmux itself
# printed. In a 120x40 window with one horizontal split, #{window_layout} read
# {59x40,...,60x40,60,...}; applying exactly that string landed
# {58x40,...,61x40,59,...}. tmux applies a layout string's cells as written
# (layout-custom.c layout_parse) and only trims or refuses a string that does
# not fit the window.
#
# Covers three routes into select-layout:
#   A. the CLI (one shot TCP): the reporter's steps, round trips of the
#      window's own string over many shapes at odd and even sizes, strings
#      with other cell sizes, extra cells trimmed, refusals (exit 1, tmux's
#      words, layout and panes untouched), the after-select-layout hook;
#   B. a control mode client: a refusal is %error, a good string %end;
#   C. the command prompt of an attached client (keys injected with
#      tests\injector.cs): a typed layout string applies exactly and a bad
#      one shows tmux's error on the status line. Skipped without a desktop.
#
# Every psmux command runs in a private -L namespace, cleaned up with
# `psmux -L <ns> kill-server` only.

$ErrorActionPreference = 'Continue'
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$psmuxDir = if ($env:PSMUX_DATA_DIR) { $env:PSMUX_DATA_DIR } else { "$env:USERPROFILE\.psmux" }
$script:TestsPassed = 0; $script:TestsFailed = 0; $script:Skipped = 0
function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Skip($msg) { Write-Host "  [SKIP] $msg" -ForegroundColor Yellow; $script:Skipped++ }
function Write-Info($msg) { Write-Host "  [INFO] $msg" -ForegroundColor DarkCyan }
function Write-Head($msg) { Write-Host "`n--- $msg ---" -ForegroundColor Yellow }

Write-Host "binary: $PSMUX" -ForegroundColor Cyan
Write-Host ((& $PSMUX -V) -join ' ') -ForegroundColor Cyan
foreach ($v in 'PSMUX_SESSION_NAME', 'PSMUX_SESSION', 'PSMUX_PANE', 'TMUX', 'TMUX_PANE') { Remove-Item "Env:$v" -EA SilentlyContinue }

$NS = 'i1142_' + [guid]::NewGuid().ToString('N').Substring(0, 8)
$TMP = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_1142_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $TMP | Out-Null
$script:Opened = @()

function P { & $PSMUX -L $NS @args }
# Runs a psmux command and returns @{ Rc; Out } with stderr folded in.
function PRc {
    $out = & $PSMUX -L $NS @args 2>&1
    @{ Rc = $LASTEXITCODE; Out = (($out | ForEach-Object { "$_" }) -join "`n").Trim() }
}

# tmux layout_checksum over the body, prefixed as #{window_layout} prints it.
function Get-Layout([string]$body) {
    $c = 0
    foreach ($b in [Text.Encoding]::ASCII.GetBytes($body)) {
        $c = (($c -shr 1) + (($c -band 1) -shl 15)) -band 0xffff
        $c = ($c + $b) -band 0xffff
    }
    '{0:x4},{1}' -f $c, $body
}
function Test-Checksum([string]$layout) {
    $sum, $body = $layout -split ',', 2
    (Get-Layout $body) -eq $layout
}

function Layout { (P display-message -p -t =probe: '#{window_layout}') -join '' }
function Visible { (P display-message -p -t =probe: '#{window_visible_layout}') -join '' }
function PaneIds { @(P list-panes -t =probe: -F '#{pane_id}') | ForEach-Object { "$_".TrimStart('%') } }

$defaultBefore = ((& $PSMUX ls 2>&1) -join "`n")

function New-Probe([int]$w, [int]$h, [string[]]$splits) {
    P kill-session -t =probe 2>$null | Out-Null
    P new-session -d -s probe -x $w -y $h | Out-Null
    foreach ($s in $splits) { P split-window -d $s -t =probe: | Out-Null }
}

try {
    # ── A. CLI ────────────────────────────────────────────────────────────
    Write-Head "A1: the reporter's steps, 120x40, one horizontal split"
    New-Probe 120 40 @('-h')
    $ids = PaneIds
    $printed = Layout
    Write-Info "#{window_layout} -> $printed"
    $r = PRc select-layout -t =probe: '0117,120x40,0,0{59x40,0,0,2,60x40,60,0,3}'
    $want = Get-Layout "120x40,0,0{59x40,0,0,$($ids[0]),60x40,60,0,$($ids[1])}"
    $got = Layout
    if ($r.Rc -eq 0 -and $got -eq $want) { Write-Pass "the issue's string lands as written: $got" }
    else { Write-Fail "issue string: rc=$($r.Rc) '$($r.Out)', want $want, got $got" }
    $r = PRc select-layout -t =probe: $printed
    $got = Layout
    if ($r.Rc -eq 0 -and $got -eq $printed) { Write-Pass "the window's own string is an identity: $got" }
    else { Write-Fail "own string: rc=$($r.Rc) '$($r.Out)', want $printed, got $got" }

    Write-Head "A2: built at 500x200, resize-window to 120x40, its own string"
    New-Probe 500 200 @('-h')
    P resize-window -t =probe: -x 120 -y 40 | Out-Null
    $before = Layout
    $r = PRc select-layout -t =probe: $before
    $after = Layout
    if ($r.Rc -eq 0 -and $after -eq $before -and $before -like '*,120x40,*') { Write-Pass "resized window round trips: $after" }
    else { Write-Fail "resized: rc=$($r.Rc) before $before after $after" }
    P set-option -wu -t =probe: window-size 2>$null | Out-Null
    $r = PRc select-layout -t =probe: $before
    if ((Layout) -eq $before) { Write-Pass "and again after set-option -wu window-size" } else { Write-Fail "after -wu window-size: $(Layout)" }

    Write-Head "A3: own string round trips over shapes, odd and even sizes"
    $shapes = @(
        @(120, 40, @('-v')), @(121, 41, @('-h')), @(121, 41, @('-v')),
        @(80, 24, @('-h', '-h')), @(80, 24, @('-v', '-v')), @(81, 25, @('-h', '-v', '-h')),
        @(101, 37, @('-h', '-v', '-h')), @(200, 50, @('-h', '-v', '-v', '-h')),
        @(59, 17, @('-v', '-h', '-v')), @(300, 90, @('-h', '-h', '-v', '-h', '-v', '-v'))
    )
    foreach ($s in $shapes) {
        $w, $h, $sp = $s
        New-Probe $w $h $sp
        $label = "${w}x$h $($sp -join ' ')"
        # uneven cells too: move the first border and the last pane's
        P resize-pane -t =probe:.0 -R 3 2>$null | Out-Null
        P resize-pane -t =probe:.0 -D 2 2>$null | Out-Null
        foreach ($pass in 'split', 'tiled', 'main-vertical') {
            if ($pass -ne 'split') { P select-layout -t =probe: $pass | Out-Null }
            $before = Layout
            $r = PRc select-layout -t =probe: $before
            $after = Layout
            $vis = Visible
            $ok = $r.Rc -eq 0 -and $after -eq $before -and $vis -eq $before -and (Test-Checksum $after)
            if ($ok) { Write-Pass "$label ($pass): $after" }
            else { Write-Fail "$label ($pass): rc=$($r.Rc) '$($r.Out)' before $before after $after visible $vis" }
        }
    }

    Write-Head "A4: strings with other cell sizes apply as written"
    New-Probe 120 40 @('-h')
    $ids = PaneIds
    foreach ($left in 2, 30, 59, 60, 61, 100, 117) {
        $want = Get-Layout "120x40,0,0{${left}x40,0,0,$($ids[0]),$(119 - $left)x40,$($left + 1),0,$($ids[1])}"
        $r = PRc select-layout -t =probe: $want
        $got = Layout
        if ($r.Rc -eq 0 -and $got -eq $want) { Write-Pass "left $left -> $got" } else { Write-Fail "left ${left}: rc=$($r.Rc) '$($r.Out)' want $want got $got" }
    }
    New-Probe 120 40 @('-h', '-v')
    $ids = PaneIds
    $want = Get-Layout "120x40,0,0[120x10,0,0,$($ids[0]),120x29,0,11{20x29,0,11,$($ids[1]),99x29,21,11,$($ids[2])}]"
    $r = PRc select-layout -t =probe: $want
    if ($r.Rc -eq 0 -and (Layout) -eq $want) { Write-Pass "nested three panes -> $(Layout)" } else { Write-Fail "nested: rc=$($r.Rc) '$($r.Out)' want $want got $(Layout)" }

    Write-Head "A5: more cells than panes, the bottom right goes (tmux 3.4 result)"
    New-Probe 120 40 @('-h')
    $ids = PaneIds
    $r = PRc select-layout -t =probe: (Get-Layout '120x40,0,0{39x40,0,0,1,39x40,40,0,2,40x40,80,0,3}')
    $want = Get-Layout "120x40,0,0{39x40,0,0,$($ids[0]),80x40,40,0,$($ids[1])}"
    $after = Layout; $n = @(PaneIds).Count
    if ($r.Rc -eq 0 -and $after -eq $want -and $n -eq 2) { Write-Pass "3 cells on 2 panes -> $after, both panes kept" }
    else { Write-Fail "trim: rc=$($r.Rc) '$($r.Out)' want $want got $after with $n panes" }

    Write-Head "A6: refusals exit 1 with tmux's cause and change nothing"
    $good = '120x40,0,0{59x40,0,0,2,60x40,60,0,3}'
    $cases = @(
        @(2, "0000,$good", 'invalid layout'),
        @(2, "$(Get-Layout $good)x", 'invalid layout'),
        @(2, (Get-Layout '120x40,0,0{59x40,0,0,1,60x30,60,0,2}'), 'size mismatch after applying layout'),
        @(3, (Get-Layout $good), 'have 3 panes but need 2'),
        @(2, 'foo', 'invalid layout')
    )
    foreach ($c in $cases) {
        $n, $lay, $cause = $c
        New-Probe 120 40 (@('-h') * ($n - 1))
        $before = Layout; $idsBefore = (PaneIds) -join ','
        $r = PRc select-layout -t =probe: $lay
        $after = Layout; $idsAfter = (PaneIds) -join ','
        $wantMsg = "${cause}: $lay"
        if ($r.Rc -eq 1 -and $r.Out -match [regex]::Escape($wantMsg) -and $after -eq $before -and $idsAfter -eq $idsBefore) {
            Write-Pass "$n panes, '$lay' -> rc 1 '$($r.Out)'"
        } else {
            Write-Fail "$n panes, '$lay': rc=$($r.Rc) '$($r.Out)' (want '$wantMsg'), layout $before -> $after, panes $idsBefore -> $idsAfter"
        }
    }
    New-Probe 120 40 @('-h')
    $r = PRc select-layout -t =probe: 'ti'
    if ($r.Rc -eq 0 -and (Layout) -like '*[[]*') { Write-Pass "'ti' is tiled (a unique start of a preset): $(Layout)" } else { Write-Fail "'ti': rc=$($r.Rc) '$($r.Out)' $(Layout)" }
    $r = PRc select-layout -t =probe: 'main'
    if ($r.Rc -eq 1 -and $r.Out -match 'invalid layout: main') { Write-Pass "'main' (two presets) -> '$($r.Out)'" } else { Write-Fail "'main': rc=$($r.Rc) '$($r.Out)'" }

    Write-Head "A7: after-select-layout fires for an applied layout only"
    New-Probe 120 40 @('-h')
    P set-hook -t =probe after-select-layout 'set -g @i1142 fired' | Out-Null
    PRc select-layout -t =probe: 'foo' | Out-Null
    Start-Sleep -Milliseconds 300
    $v1 = (P show -gv '@i1142' 2>$null) -join ''
    PRc select-layout -t =probe: (Layout) | Out-Null
    Start-Sleep -Milliseconds 300
    $v2 = (P show -gv '@i1142' 2>$null) -join ''
    if ($v1 -eq '' -and $v2 -eq 'fired') { Write-Pass "refused: no hook; applied: hook fired" } else { Write-Fail "hook after refusal '$v1', after apply '$v2'" }

    # ── B. control mode ───────────────────────────────────────────────────
    Write-Head "B: a control client gets %error for a refusal and %end for a good string"
    New-Probe 120 40 @('-h')
    $own = Layout
    $psi = [System.Diagnostics.ProcessStartInfo]::new($PSMUX, "-L $NS -CC attach -t probe")
    $psi.RedirectStandardInput = $true; $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
    $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
    $cc = [System.Diagnostics.Process]::Start($psi)
    $script:Opened += $cc.Id
    $lines = [System.Collections.Generic.List[string]]::new()
    $pending = $cc.StandardOutput.ReadLineAsync()
    function Read-Until([scriptblock]$done, [int]$ms) {
        $deadline = (Get-Date).AddMilliseconds($ms)
        while ((Get-Date) -lt $deadline) {
            if ($script:pending.Wait(100)) {
                $l = $script:pending.Result
                if ($null -eq $l) { break }
                $lines.Add($l)
                $script:pending = $cc.StandardOutput.ReadLineAsync()
                if (& $done) { return $true }
            }
        }
        return [bool](& $done)
    }
    $script:pending = $pending
    # the attach's own %begin/%end block comes first
    Read-Until { @($lines | Where-Object { $_ -match '^%(end|error) ' }).Count -gt 0 } 5000 | Out-Null
    Start-Sleep -Milliseconds 300
    function CC([string]$cmd) {
        $from = $lines.Count
        $cc.StandardInput.WriteLine($cmd); $cc.StandardInput.Flush()
        Read-Until { @($lines | Select-Object -Skip $from | Where-Object { $_ -match '^%(end|error) ' }).Count -gt 0 } 5000 | Out-Null
        $block = @($lines | Select-Object -Skip $from)
        $end = @($block | Where-Object { $_ -match '^%(end|error) ' } | Select-Object -First 1)
        @{ End = if ($end) { ($end[0] -split ' ')[0] } else { '' }; Body = (($block | Where-Object { $_ -notmatch '^%' }) -join ' ') }
    }
    $r1 = CC "select-layout -t =probe: 0000,$good"
    if ($r1.End -eq '%error' -and $r1.Body -match 'invalid layout') { Write-Pass "-CC bad checksum -> %error '$($r1.Body)'" } else { Write-Fail "-CC bad checksum: end '$($r1.End)' body '$($r1.Body)'" }
    $r2 = CC "select-layout -t =probe: '$own'"
    if ($r2.End -eq '%end' -and (Layout) -eq $own) { Write-Pass "-CC own string -> %end, layout $(Layout)" } else { Write-Fail "-CC own string: end '$($r2.End)' body '$($r2.Body)' layout $(Layout)" }
    try { $cc.StandardInput.Close() } catch {}
    if (-not $cc.WaitForExit(3000)) { try { $cc.Kill() } catch {} }

    # ── C. command prompt of an attached client ───────────────────────────
    Write-Head "C: the command prompt applies a typed string and shows a refusal"
    $csc = Join-Path ([Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()) 'csc.exe'
    if (-not (Test-Path $csc)) {
        $csc = Get-ChildItem 'C:\Windows\Microsoft.NET\Framework64\v4*\csc.exe' -EA SilentlyContinue | Select-Object -First 1 -ExpandProperty FullName
    }
    $INJ = Join-Path $TMP 'psmux_injector_1142.exe'
    $PROBE = Join-Path $TMP 'cursorprobe1142.exe'
    if ($csc -and (Test-Path $csc)) {
        & $csc /nologo /optimize /out:$INJ (Join-Path $PSScriptRoot 'injector.cs') 2>&1 | Out-Null
        & $csc /nologo /optimize /out:$PROBE (Join-Path $PSScriptRoot 'cursorprobe.cs') 2>&1 | Out-Null
    }
    $mySession = (Get-Process -Id $PID).SessionId
    $interactive = $mySession -ne 0 -and @(Get-Process explorer -EA SilentlyContinue | Where-Object { $_.SessionId -eq $mySession }).Count -gt 0
    if (-not (Test-Path $INJ) -or -not (Test-Path $PROBE)) { Write-Skip 'csc.exe unavailable: no injector' }
    elseif (-not $interactive) { Write-Skip 'no interactive desktop' }
    else {
        . (Join-Path $PSScriptRoot 'injector_guard.ps1')
        P kill-session -t =probe 2>$null | Out-Null
        $client = Start-Process -FilePath $PSMUX -ArgumentList '-L', $NS, 'new-session', '-s', 'probe' -PassThru
        $script:Opened += $client.Id
        $up = $false
        for ($i = 0; $i -lt 60 -and -not $up; $i++) { Start-Sleep -Milliseconds 250; P has-session -t =probe 2>$null | Out-Null; $up = $LASTEXITCODE -eq 0 }
        Start-Sleep -Milliseconds 2000
        P split-window -d -h -t =probe: | Out-Null
        Start-Sleep -Milliseconds 500
        $ids = PaneIds
        $own = Layout
        if (-not $up -or $own -notmatch '^[0-9a-f]{4},(\d+)x(\d+),0,0\{') { Write-Fail "attached client did not come up with a split: '$own'" }
        else {
            $W = [int]$Matches[1]; $H = [int]$Matches[2]
            $left = [int][math]::Floor($W / 3)
            $want = Get-Layout "${W}x$H,0,0{${left}x$H,0,0,$($ids[0]),$($W - $left - 1)x$H,$($left + 1),0,$($ids[1])}"
            # Opens the prompt, types the command (its braces as the
            # injector's {LBRACE} / {RBRACE}) and presses Enter.
            function Type-Command([string]$text) {
                $k = $text.Replace('{', "`u{1}").Replace('}', "`u{2}").Replace("`u{1}", '{LBRACE}').Replace("`u{2}", '{RBRACE}')
                Invoke-GuardedInjector -Injector $INJ -ClientPid $client.Id -Keys ("^b{SLEEP:300}:" + $k + "{ENTER}") -RequireDelivery
            }
            P set -g display-time 5000 | Out-Null
            $sent = Type-Command "select-layout $want"
            if (-not $sent) {
                if ($script:InjectorBlocked) { Write-Skip "injector blocked: $($script:InjectorBlocked)" } else { Write-Fail 'the keys were not delivered' }
            } else {
                Start-Sleep -Milliseconds 1200
                $got = Layout
                if ($got -eq $want) { Write-Pass "prompt, unquoted: $got" } else { Write-Fail "prompt, unquoted: want $want got $got (own was $own)" }
                Type-Command "select-layout '$own'" | Out-Null
                Start-Sleep -Milliseconds 1200
                $got = Layout
                if ($got -eq $own) { Write-Pass "prompt, quoted own string: $got" } else { Write-Fail "prompt, quoted own string: want $own got $got" }
                Type-Command "select-layout 0000,${W}x$H,0,0" | Out-Null
                Start-Sleep -Milliseconds 400
                $f = Join-Path $TMP 'screen.json'
                Start-Process -FilePath $PROBE -ArgumentList "$($client.Id)", "`"$f`"", '1', '10', '1' -Wait -WindowStyle Hidden | Out-Null
                $screen = if (Test-Path $f) { ((Get-Content $f -Raw -Encoding UTF8 | ConvertFrom-Json).screen) -join "`n" } else { '' }
                $got = Layout
                if ($screen -match [regex]::Escape("invalid layout: 0000,${W}x$H,0,0") -and $got -eq $own) { Write-Pass 'prompt refusal shows tmux''s error on the status line, layout kept' }
                else { Write-Fail "prompt refusal: layout $got (want $own); status error on screen: $($screen -match 'invalid layout')" }
            }
        }
    }
} finally {
    & $PSMUX -L $NS kill-server 2>$null | Out-Null
    Start-Sleep -Milliseconds 500
    foreach ($id in $script:Opened) { try { Stop-Process -Id $id -Force -EA SilentlyContinue } catch {} }
    Get-ChildItem "$psmuxDir\${NS}__*" -EA SilentlyContinue | Remove-Item -Force -EA SilentlyContinue
    Remove-Item $TMP -Recurse -Force -EA SilentlyContinue
}

$defaultAfter = ((& $PSMUX ls 2>&1) -join "`n")
if ($defaultAfter -ne $defaultBefore) { Write-Fail "the default namespace changed: '$defaultBefore' -> '$defaultAfter'" }

Write-Host "`nPassed: $script:TestsPassed  Failed: $script:TestsFailed  Skipped: $script:Skipped"
exit $script:TestsFailed
