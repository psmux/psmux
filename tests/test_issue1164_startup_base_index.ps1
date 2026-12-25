# Issue #1164 follow up: with
#     set -g @plugin 'psmux-plugins/psmux-sensible'
#     set -g base-index 0
#     set -g pane-base-index 0
# in ~/.psmux.conf the window tab on the status line first showed index 1 and
# then 0. tmux runs the whole config before the client's new-session, so the
# first window is created with the configured base-index and the very first
# frame already says 0.
#
# This suite records the attached client's whole VT stream from its first
# byte under a real pseudo console (tests/conptycap.cs, CONPTYCAP_STAMPS),
# replays it on a small screen model and keeps every distinct state of the
# status row (row 30) with the time it appeared. It checks that the first
# window's tab never shows any index but the configured one, and asks the
# server afterwards for the window and pane indexes.
#
# It writes ~/.psmux.conf and kills every psmux server (the warm pool only
# serves the default namespace and clients without -f), so it refuses to run
# without -Sandbox (a disposable VM).
#
# -InstallSensible copies psmux-sensible (next to this script) into
# ~/.psmux/plugins, like the reporter's setup. It sets base-index and
# pane-base-index 1 with -o, so the config's 0 must still win.
param([string]$Bin = "", [switch]$Sandbox, [int]$Runs = 3, [switch]$InstallSensible, [string]$Only = "")

$ErrorActionPreference = "Continue"
$script:pass = 0
$script:fail = 0
function Write-Test($msg) { Write-Host "  TEST: $msg" -ForegroundColor Yellow }
function Add-Result($name, $ok, $detail) {
    if ($ok) { Write-Host "  PASS: $name $detail" -ForegroundColor Green; $script:pass++ }
    else     { Write-Host "  FAIL: $name $detail" -ForegroundColor Red;   $script:fail++ }
}
if (-not $Sandbox -and -not $env:PSMUX_ALLOW_DESTRUCTIVE_TESTS) {
    Write-Host "  SKIP: needs -Sandbox (it rewrites ~/.psmux.conf and kills every psmux server)" -ForegroundColor Yellow
    exit 0
}
if (-not $Bin) { $Bin = $env:PSMUX_TEST_BIN }
if (-not $Bin) { $c = Get-Command psmux -EA SilentlyContinue; if ($c) { $Bin = $c.Source } }
if (-not $Bin) { Write-Error "psmux binary not found"; exit 1 }
foreach ($n in @('PSMUX_CONFIG_FILE', 'PSMUX_SERVER_MODE', 'PSMUX_DATA_DIR', 'TMUX', 'PSMUX_SESSION')) { Remove-Item "Env:$n" -EA SilentlyContinue }

Write-Host "`n=== #1164 base-index on the first frame ===" -ForegroundColor Cyan
Write-Host "  Binary: $Bin   Windows build: $([Environment]::OSVersion.Version)"
& $Bin -V

$csc = "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
$cap = Join-Path $env:TEMP "psmux_conptycap1164b.exe"
& $csc /nologo /optimize /out:$cap (Join-Path $PSScriptRoot "conptycap.cs") 2>&1 | Out-Null
if (-not (Test-Path $cap)) { Add-Result "conptycap compiled" $false ""; exit 1 }

$plugDir = Join-Path $HOME ".psmux\plugins\psmux-sensible"
if ($InstallSensible) {
    $src = Join-Path $PSScriptRoot "psmux-sensible"
    if (-not (Test-Path $src)) { Add-Result "psmux-sensible copied in next to the suite" $false $src; exit 1 }
    New-Item -ItemType Directory -Force (Split-Path $plugDir) | Out-Null
    Copy-Item $src -Destination (Split-Path $plugDir) -Recurse -Force
    Write-Host "  installed psmux-sensible into $plugDir"
}

$confPath = Join-Path $HOME ".psmux.conf"
$backup = $null
if (Test-Path $confPath) { $backup = Get-Content $confPath -Raw }
$work = Join-Path $PSScriptRoot "captures1164b"
New-Item -ItemType Directory -Force $work | Out-Null

function Stop-AllServers {
    & $Bin kill-server -a 2>&1 | Out-Null
    for ($i = 0; $i -lt 40; $i++) {
        $left = @(Get-CimInstance Win32_Process -Filter "Name='psmux.exe'" -EA SilentlyContinue | Where-Object { $_.CommandLine -match '\bserver\b' })
        if ($left.Count -eq 0) { return }
        Start-Sleep -Milliseconds 250
    }
}

# Replay the stream on a 120x30 screen and return every distinct state of
# row 30 (the status line) with the time of the chunk that produced it.
function Get-StatusStates([string]$binFile, [string]$stampsFile) {
    $W = 120; $H = 30
    $bytes = [IO.File]::ReadAllBytes($binFile)
    $text = [Text.Encoding]::UTF8.GetString($bytes)
    # Byte offsets of chunks map to char offsets: decode chunk by chunk.
    $stamps = @(Get-Content $stampsFile | ForEach-Object { $f = $_ -split ' '; [pscustomobject]@{ Ms = [double]$f[0]; Off = [long]$f[1]; Len = [long]$f[2] } })
    $grid = New-Object 'char[][]' $H
    for ($r = 0; $r -lt $H; $r++) { $grid[$r] = (' ' * $W).ToCharArray() }
    $row = 0; $col = 0
    $states = New-Object System.Collections.Generic.List[object]
    $last = $null
    $rx = [regex]"\x1b\[([0-9;?]*)([ -/]*)([@-~])|\x1b\][^\x07\x1b]*(\x07|\x1b\\)|\x1b[()][0-9A-Za-z]|\x1b[=>78DEMc]|[\x00-\x1f]|[^\x00-\x1f\x1b]+"
    $dec = [Text.Encoding]::UTF8.GetDecoder()
    foreach ($s in $stamps) {
        $chars = New-Object 'char[]' ([int]$s.Len * 2 + 8)
        $n = $dec.GetChars($bytes, [int]$s.Off, [int]$s.Len, $chars, 0)
        $chunk = New-Object string ($chars, 0, $n)
        foreach ($m in $rx.Matches($chunk)) {
            $v = $m.Value
            if ($v[0] -eq [char]27) {
                if ($m.Groups[3].Success) {
                    $p = $m.Groups[1].Value; $f = $m.Groups[3].Value
                    $nums = @($p.TrimStart('?') -split ';' | ForEach-Object { if ($_ -match '^\d+$') { [int]$_ } else { 0 } })
                    $a = $(if ($nums.Count -and $nums[0] -gt 0) { $nums[0] } else { 1 })
                    switch -CaseSensitive ($f) {
                        'H' { $row = [Math]::Max(0, $a - 1); $col = $(if ($nums.Count -gt 1 -and $nums[1] -gt 0) { $nums[1] - 1 } else { 0 }) }
                        'f' { $row = [Math]::Max(0, $a - 1); $col = $(if ($nums.Count -gt 1 -and $nums[1] -gt 0) { $nums[1] - 1 } else { 0 }) }
                        'd' { $row = $a - 1 }
                        'G' { $col = $a - 1 }
                        '`' { $col = $a - 1 }
                        'C' { $col += $a }
                        'D' { $col = [Math]::Max(0, $col - $a) }
                        'A' { $row = [Math]::Max(0, $row - $a) }
                        'B' { $row += $a }
                        'X' { for ($i = 0; $i -lt $a -and $col + $i -lt $W; $i++) { if ($row -lt $H) { $grid[$row][$col + $i] = ' ' } } }
                        'K' {
                            $mode = $(if ($nums.Count) { $nums[0] } else { 0 })
                            if ($row -lt $H) {
                                if ($mode -eq 0) { for ($i = $col; $i -lt $W; $i++) { $grid[$row][$i] = ' ' } }
                                elseif ($mode -eq 1) { for ($i = 0; $i -le [Math]::Min($col, $W - 1); $i++) { $grid[$row][$i] = ' ' } }
                                else { for ($i = 0; $i -lt $W; $i++) { $grid[$row][$i] = ' ' } }
                            }
                        }
                        'J' {
                            $mode = $(if ($nums.Count) { $nums[0] } else { 0 })
                            if ($mode -eq 2 -or $mode -eq 3) { for ($r = 0; $r -lt $H; $r++) { $grid[$r] = (' ' * $W).ToCharArray() } }
                        }
                    }
                }
                continue
            }
            if ($v.Length -eq 1 -and [int][char]$v[0] -lt 32) {
                switch ([int][char]$v[0]) { 13 { $col = 0 } 10 { $row = [Math]::Min($H - 1, $row + 1) } 8 { $col = [Math]::Max(0, $col - 1) } }
                continue
            }
            foreach ($ch in $v.ToCharArray()) {
                if ($row -lt $H -and $col -lt $W) { $grid[$row][$col] = $ch }
                $col++
            }
        }
        $line = (New-Object string (, $grid[$H - 1])).TrimEnd()
        if ($line -ne $last) { $states.Add([pscustomobject]@{ Ms = $s.Ms; Line = $line }); $last = $line }
    }
    return $states
}

# The first window tab on the status row: "[session] N:name*" by default.
function Get-TabIndexes($states) {
    $out = @()
    foreach ($st in $states) { if ($st.Line -match '^\[[^\]]*\]\s+(\d+):') { $out += [pscustomobject]@{ Ms = $st.Ms; Index = [int]$Matches[1]; Line = $st.Line } } }
    return $out
}

function Invoke-Case([string]$name, [string[]]$confLines, [int]$wantWin, [int]$wantPane) {
    Write-Test "$name : config = $($confLines -join ' | ')"
    Set-Content -Path $confPath -Value ($confLines -join "`n") -Encoding UTF8
    for ($run = 1; $run -le $Runs; $run++) {
        Stop-AllServers
        $sess = "c$run"
        $out = Join-Path $work "$name-$run.bin"
        $env:CONPTYCAP_STAMPS = "$out.stamps"
        $env:CONPTYCAP_DRAIN_MS = "3500"
        $p = Start-Process -FilePath $cap -ArgumentList @($out, "120", "30", "0", "`"$Bin`" new-session -s $sess") -PassThru -WindowStyle Hidden
        $p.WaitForExit(30000) | Out-Null
        Remove-Item Env:CONPTYCAP_STAMPS, Env:CONPTYCAP_DRAIN_MS -EA SilentlyContinue
        $states = Get-StatusStates $out "$out.stamps"
        $tabs = @(Get-TabIndexes $states)
        Write-Host "    run ${run}: status row states (ms: first window tab index):"
        foreach ($t in ($tabs | Select-Object -First 8)) { Write-Host ("      {0,7:0.0} ms  {1}   |{2}|" -f $t.Ms, $t.Index, $t.Line.Substring(0, [Math]::Min(60, $t.Line.Length))) }
        $wrong = @($tabs | Where-Object { $_.Index -ne $wantWin })
        $seq = (@($tabs | ForEach-Object { $_.Index }) -join ',')
        Add-Result "$name run ${run}: a status row with a window tab was drawn" ($tabs.Count -gt 0) ""
        $detail = "indexes in order: $seq"
        if ($wrong.Count) {
            $right = @($tabs | Where-Object { $_.Index -eq $wantWin } | Select-Object -First 1)
            $detail += "; first wrong at $($wrong[0].Ms) ms, first right at $(if ($right.Count) { $right[0].Ms } else { 'never' }) ms"
        }
        Add-Result "$name run ${run}: the first window tab only ever shows index $wantWin" ($tabs.Count -gt 0 -and $wrong.Count -eq 0) $detail
        $got = (& $Bin display-message -p -t "${sess}:" '#{window_index} #{pane_index} #{base-index} #{pane-base-index}' 2>&1 | Out-String).Trim()
        Add-Result "$name run ${run}: server reports window $wantWin pane $wantPane" ($got -match "^$wantWin $wantPane\b") "got '$got'"
        if ($run -eq 1) {
            $nw = (& $Bin new-window -d -t "${sess}:" -P -F '#{window_index}' 2>&1 | Out-String).Trim()
            Add-Result "$name : a later new-window gets index $($wantWin + 1)" ($nw -eq "$($wantWin + 1)") "got '$nw'"
            $sp = (& $Bin split-window -d -t "${sess}:$wantWin" -P -F '#{pane_index}' 2>&1 | Out-String).Trim()
            Add-Result "$name : a later split gets pane index $($wantPane + 1)" ($sp -eq "$($wantPane + 1)") "got '$sp'"
        }
    }
}

$sensible = "set -g @plugin 'psmux-plugins/psmux-sensible'"
$cases = @(
    @{ N = 'reporter';   L = @($sensible, 'set -g base-index 0', 'set -g pane-base-index 0'); W = 0; P = 0 },
    @{ N = 'sensfirst';  L = @($sensible, "run-shell 'exit 0'", 'set -g base-index 0', 'set -g pane-base-index 0'); W = 0; P = 0 },
    @{ N = 'runsensible'; L = @("run-shell 'exit 0'", $sensible, 'set -g base-index 0', 'set -g pane-base-index 0'); W = 0; P = 0 },
    @{ N = 'runshell0';  L = @("run-shell 'exit 0'", 'set -g base-index 0', 'set -g pane-base-index 0'); W = 0; P = 0 },
    @{ N = 'runshell5';  L = @("run-shell 'exit 0'", 'set -g base-index 5', 'set -g pane-base-index 3'); W = 5; P = 3 },
    @{ N = 'plain5';     L = @('set -g base-index 5', 'set -g pane-base-index 3'); W = 5; P = 3 }
)
foreach ($c in $cases) {
    if ($Only -and $c.N -notmatch $Only) { continue }
    Invoke-Case $c.N $c.L $c.W $c.P
}

# Not part of this fix, printed for the record: tmux numbers a window once,
# when it is made, and a later `set base-index` leaves it alone; psmux shifts
# existing windows by the difference (rebase_window_indices). The fix relies
# on that shift: it makes applying base-index early or late give the same
# numbers.
if (-not $Only -or 'runtime' -match $Only) {
    Write-Test "runtime: set -g base-index after the first window exists (information only)"
    Set-Content -Path $confPath -Value "set -g base-index 2" -Encoding UTF8
    Stop-AllServers
    & $Bin new-session -d -s rt 2>&1 | Out-Null
    $before = (& $Bin display-message -p -t 'rt:' '#{window_index}' 2>&1 | Out-String).Trim()
    & $Bin set -g base-index 7 2>&1 | Out-Null
    $after = (& $Bin list-windows -t rt -F '#{window_index}' 2>&1 | Out-String).Trim()
    Add-Result "runtime: first window created at 2" ($before -eq '2') "got '$before'"
    Write-Host "  INFO: after set -g base-index 7 the first window is '$after' (tmux keeps 2, psmux shifts it)"
}

Stop-AllServers
if ($null -ne $backup) { Set-Content -Path $confPath -Value $backup -NoNewline } else { Remove-Item $confPath -EA SilentlyContinue }
if ($InstallSensible) { Remove-Item $plugDir -Recurse -Force -EA SilentlyContinue }
Write-Host "`n  RESULT: $script:pass passed, $script:fail failed"
if ($script:fail -gt 0) { exit 1 } else { exit 0 }
