# Issue #1214: with `window-size largest` and a taller client attached, the
# shorter client drew the cursor on its last row, not where the program put it.
# Issue #1215: `attach-session -f ignore-size` changed nothing; the client's size
# still counted and list-clients did not show the flag.
#
# GROUND TRUTH: real clients under pseudoconsoles of their own size
# (tests\conpty697.cs), whose console tests\cursorprobe.cs reads. The program in
# the pane writes "L<row>" on every row, so the row under a client's cursor must
# say the pane's own #{cursor_y}.
#
# Measured in tmux 3.4 with the same clients (120x30 and 120x60, a 59 row pane):
#   cursor at row 53   short client shows L30 to L58, cursor on L53
#   cursor at 28 or 3  it shows L0 to L28 instead: the view follows the cursor
#   -f ignore-size     120x29 for largest, latest and smallest, flag listed
#
# Private PSMUX_DATA_DIR and an -L namespace. PSMUX_TEST_BIN or PSMUX_EXE picks
# the binary.
$ErrorActionPreference = 'Continue'
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } elseif ($env:PSMUX_EXE) { $env:PSMUX_EXE } else { (Get-Command psmux -EA Stop).Source }
Get-ChildItem Env: | Where-Object { $_.Name -match '^(PSMUX_|TMUX)|^SHELL$' -and $_.Name -ne 'PSMUX_SERVER_MODE' } | ForEach-Object { Remove-Item "Env:$($_.Name)" }
$script:Passed = 0; $script:Failed = 0
function Check($ok, $what, $got) {
    if ($ok) { Write-Host "  [PASS] $what ($got)" -ForegroundColor Green; $script:Passed++ }
    else { Write-Host "  [FAIL] $what, got $got" -ForegroundColor Red; $script:Failed++ }
}
$root = Join-Path ([IO.Path]::GetTempPath()) ("psmux_1214_" + [guid]::NewGuid().ToString('N').Substring(0, 6))
New-Item -ItemType Directory -Force $root | Out-Null
$env:PSMUX_DATA_DIR = $root
$csc = 'C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe'
foreach ($t in 'conpty697', 'cursorprobe') { & $csc /nologo /optimize /out:"$root\$t.exe" "$PSScriptRoot\$t.cs" 2>&1 | Out-Null }
if (-not (Test-Path "$root\conpty697.exe") -or -not (Test-Path "$root\cursorprobe.exe")) { Write-Host '  [FAIL] the harness did not compile'; exit 1 }
'WAIT 120000', 'END' | Set-Content "$root\hold.txt"
$shell = (Get-Process -Id $PID).Path
@'
param($At, $Hidden)
$e = [string][char]27; $was = 0
while ($true) {
    $n = [Console]::WindowHeight
    if ($n -ne $was) {
        $was = $n; $s = "$e[?25l"
        for ($i = 0; $i -lt $n; $i++) { $s += "$e[$($i + 1);1HL$i$e[K" }
        $y = switch ($At) { 'low' { $n - 5 } 'mid' { [math]::Floor($n / 2) } 'top' { 4 } }
        $s += "$e[$y;5H"; if (-not $Hidden) { $s += "$e[?25h" }
        [Console]::Write($s)
    }
    Start-Sleep -Milliseconds 100
}
'@ | Set-Content "$root\rows.ps1"

$script:clients = @(); $script:n = 0; $script:nss = @()
function Client($cols, $rows, [string[]]$a) {
    $script:n++
    $argv = @("$root\hold.txt", "$root\out$($script:n)", $cols, $rows, 0, "`"$PSMUX`"", '-L', $script:ns) + $a
    $p = Start-Process "$root\conpty697.exe" -ArgumentList $argv -PassThru -WindowStyle Hidden
    $script:clients += $p; $p
}
function P { & $PSMUX -L $script:ns @args 2>&1 }
function Until([scriptblock]$b, $sec = 20) { $sw = [Diagnostics.Stopwatch]::StartNew(); while ($sw.Elapsed.TotalSeconds -lt $sec) { if (& $b) { return $true }; Start-Sleep -Milliseconds 200 }; $false }
function Pane { "$(P display-message -p -t p '#{pane_width}x#{pane_height}')".Trim() }
# The client's console: "L<n> column", what its cursor is on, and its first row.
function See($p) {
    $kid = (Get-CimInstance Win32_Process -Filter "ParentProcessId=$($p.Id) AND Name LIKE 'psmux%'" | Select-Object -First 1).ProcessId
    $j = "$root\see.json"; Remove-Item $j -EA SilentlyContinue
    Start-Process "$root\cursorprobe.exe" -ArgumentList $kid, $j, 1, 1, 1 -Wait -WindowStyle Hidden
    $o = Get-Content $j -Raw | ConvertFrom-Json
    $row = $o.cursorY - $o.winTop
    [pscustomobject]@{ On = "$($o.screen[$row])".Trim(); Row = $row; X = $o.cursorX; First = "$($o.screen[0])".Trim() }
}
function Begin($opt) {
    $script:ns = 'two' + [guid]::NewGuid().ToString('N').Substring(0, 6); $script:nss += $script:ns; $script:clients = @()
    $script:opt = $opt
}
function End-Round {
    P kill-server | Out-Null; Start-Sleep -Milliseconds 400
    foreach ($c in $script:clients) { if (-not $c.HasExited) { Stop-Process -Id $c.Id -Force -EA SilentlyContinue } }
}
Write-Host "binary: $PSMUX ($((& $PSMUX -V) -join ' '))"
try {
    Write-Host "`n[#1214] the cursor on the shorter client" -ForegroundColor Yellow
    foreach ($c in @{ at = 'low'; h = '' }, @{ at = 'mid'; h = '' }, @{ at = 'top'; h = '' }, @{ at = 'low'; h = 'hidden' }) {
        Begin
        $short = Client 120 30 @('new-session', '-s', 'p', '-n', 'w', $shell, '-NoProfile', '-File', "$root\rows.ps1", $c.at, $c.h)
        $null = Until { (Pane) -eq '120x29' }
        P set-option -g window-size largest | Out-Null
        $name = "cursor $($c.at) $($c.h)".Trim()
        $null = Until { $cy = "$(P display-message -p -t p '#{cursor_y}')".Trim(); $v = See $short; $v.On -eq "L$cy" -and $cy -ne '0' }
        $v = See $short; $cy = "$(P display-message -p -t p '#{cursor_y}')".Trim()
        Check ($v.On -eq "L$cy") "${name}: alone, on L$cy" "[$($v.On)] row $($v.Row)"
        $tall = Client 120 60 @('attach-session', '-t', 'p')
        $grew = Until { (Pane) -eq '120x59' }
        # the program has redrawn for 59 rows and the tall client shows it
        $null = Until { $script:cy = "$(P display-message -p -t p '#{cursor_y}')".Trim(); $script:t = See $tall; $script:t.On -eq "L$($script:cy)" -and [int]$script:cy -eq @{ low = 53; mid = 28; top = 3 }[$c.at] }
        Check ($grew -and $t.On -eq "L$cy") "${name}: the tall client is on L$cy" "[$($t.On)] row $($t.Row), pane $(Pane)"
        $null = Until { (See $short).On -eq "L$cy" } 5
        $v = See $short
        # The pane's own column: the inbox conhost does not pass on where a
        # hidden cursor was put, and leaves it at the end of what was written.
        $cx = [int]"$(P display-message -p -t p '#{cursor_x}')".Trim()
        Check ($v.On -eq "L$cy" -and $v.X -eq $cx) "${name}: the short client is on L$cy, column $cx" "[$($v.On)] row $($v.Row) column $($v.X), its first row [$($v.First)]"
        $first = if ($c.at -eq 'low') { 'L30' } else { 'L0' }
        Check ($v.First -eq $first) "${name}: its first row is $first" "[$($v.First)]"
        End-Round
    }

    Write-Host "`n[#1215] attach-session -f ignore-size" -ForegroundColor Yellow
    foreach ($c in @(
            @{ size = 'largest'; f = @(); want = '120x59' }
            @{ size = 'largest'; f = @('-f', 'ignore-size'); want = '120x29' }
            @{ size = 'latest'; f = @(); want = '100x59' }
            @{ size = 'latest'; f = @('-f', 'ignore-size'); want = '120x29' }
            @{ size = 'smallest'; f = @('-f', 'ignore-size'); want = '120x29' }
            @{ size = 'latest'; f = @('-f', 'read-only,ignore-size'); want = '120x29'; ro = $true })) {
        Begin
        $first = Client 120 30 @('new-session', '-s', 'p')
        $null = Until { (Pane) -eq '120x29' }
        P set-option -g window-size $c.size | Out-Null
        $second = Client 100 60 (@('attach-session') + $c.f + @('-t', '=p'))
        $null = Until { @(P list-clients -F '#{client_width}').Count -eq 2 }
        if ($c.f) { Start-Sleep -Milliseconds 1500 } else { $null = Until { (Pane) -eq $c.want } 8 }
        $label = "$($c.size) $($c.f -join ' ')".Trim()
        Check ((Pane) -eq $c.want) "${label}: pane $($c.want)" (Pane)
        $flags = @(P list-clients -F '#{client_width} #{client_flags}') -match '^100 '
        Check (("$flags" -match 'ignore-size') -eq [bool]$c.f) "${label}: listed $(if ($c.f) { 'with' } else { 'without' }) ignore-size" "$flags"
        if ($c.ro) { Check ("$flags" -match 'read-only') "${label}: and read-only" "$flags" }
        End-Round
    }
    Begin
    $first = Client 120 30 @('new-session', '-s', 'p'); $null = Until { (Pane) -eq '120x29' }
    P set-option -g window-size latest | Out-Null
    $second = Client 100 60 @('new-session', '-A', '-f', 'ignore-size', '-s', 'p')
    $null = Until { @(P list-clients -F '#{client_width}').Count -eq 2 }; Start-Sleep -Milliseconds 1500
    Check ((Pane) -eq '120x29') 'new-session -A -f ignore-size: pane 120x29' (Pane)
    End-Round
} finally {
    foreach ($x in $script:nss) { & $PSMUX -L $x kill-server 2>&1 | Out-Null }
    foreach ($c in $script:clients) { if (-not $c.HasExited) { Stop-Process -Id $c.Id -Force -EA SilentlyContinue } }
    Start-Sleep -Milliseconds 700
    Remove-Item -Recurse -Force $root -EA SilentlyContinue
}
Write-Host "`nResults: $($script:Passed) passed, $($script:Failed) failed"
exit $script:Failed
