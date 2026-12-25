# Issue #1164: with a coloured status-style in ~/.psmux.conf (the solarized
# palette from seebi/tmux-colors-solarized), the status line first drew in
# the default colours (bg=green, fg=black) and switched to the config's a
# moment later. tmux loads the config before the first client draws, so the
# very first frame already has the configured colours.
#
# This suite records the attached client's whole VT stream from its first
# byte under a real pseudo console (tests/conptycap.cs with CONPTYCAP_STAMPS,
# one timestamp per read), decodes every SGR background, and checks that no
# default green background is ever drawn before, or instead of, the
# configured colour235. It does it twice:
#   cold: no server at all, `psmux new-session` starts one
#   warm: a warm standby exists, `psmux new-session` claims it
#
# The warm pool only serves the DEFAULT namespace and only a client that runs
# without -f or PSMUX_CONFIG_FILE, and the reporter's config lives in
# ~/.psmux.conf. So this suite writes ~/.psmux.conf and kills every psmux
# server: it refuses to run unless -Sandbox is passed (a disposable VM).

# -PtyFlags 8 is PSEUDOCONSOLE_PASSTHROUGH_MODE: the client's own bytes, every
# frame. 0 lets conhost re-render, which paints only the latest state of each
# interval and can hide a frame that lived for a few milliseconds.
#
# -Prelude puts lines in front of the reporter's colours. A config whose
# colours come after a command (run-shell, if-shell, new-window, ...) is the
# common real world shape: psmux kept every line after the first command for
# a source job that runs once the server loop is up (#842), so the status
# style arrived after the first frames.
param([string]$Bin = "", [switch]$Sandbox, [int]$Runs = 3, [int]$PtyFlags = 8, [string[]]$Prelude = @(), [string]$Label = "")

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

Write-Host "`n=== #1164 status colours on the first frame ===" -ForegroundColor Cyan
Write-Host "  Binary: $Bin   pseudo console flags: $PtyFlags   Windows build: $([Environment]::OSVersion.Version)"
& $Bin -V

$csc = "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
$cap = Join-Path $env:TEMP "psmux_conptycap1164.exe"
& $csc /nologo /optimize /out:$cap (Join-Path $PSScriptRoot "conptycap.cs") 2>&1 | Out-Null
if (-not (Test-Path $cap)) { Add-Result "conptycap compiled" $false ""; exit 1 }

# The reporter's config, verbatim (issue #1164).
$conf = @'
# ------------------------------------------------------------------------------
# COLOUR (Solarized 256)
# ------------------------------------------------------------------------------

# default statusbar colors
set-option -g status-style fg=colour136,bg=colour235 #yellow and base02

# default window title colors
set-window-option -g window-status-style fg=colour244,bg=default #base0 and default
#set-window-option -g window-status-style dim

# active window title colors
set-window-option -g window-status-current-style fg=colour166,bg=default #orange and default
#set-window-option -g window-status-current-style bright

# pane border
set-option -g pane-border-style fg=colour235 #base02
set-option -g pane-active-border-style fg=colour240 #base01

# message text
set-option -g message-style fg=colour166,bg=colour235 #orange and base02
'@
if ($Prelude.Count) { $conf = (($Prelude -join "`n") + "`n" + $conf) }
Write-Host "  config prelude: $(if ($Prelude.Count) { $Prelude -join ' | ' } else { '(none, the reporter''s config exactly)' })"
$confPath = Join-Path $HOME ".psmux.conf"
$backup = $null
if (Test-Path $confPath) { $backup = Get-Content $confPath -Raw }
Set-Content -Path $confPath -Value $conf -Encoding UTF8

# Next to the suite, so a VM run copies the raw captures back.
$work = Join-Path (Split-Path $PSScriptRoot) ("captures1164_flags$PtyFlags$Label")
New-Item -ItemType Directory -Force $work | Out-Null

function Stop-AllServers {
    & $Bin kill-server -a 2>&1 | Out-Null
    for ($i = 0; $i -lt 40; $i++) {
        $left = @(Get-CimInstance Win32_Process -Filter "Name='psmux.exe'" -EA SilentlyContinue | Where-Object { $_.CommandLine -match '\bserver\b' })
        if ($left.Count -eq 0) { return }
        Start-Sleep -Milliseconds 250
    }
}

# A background colour from one SGR parameter list, as a short name:
# "i<n>" for 40-47/100-107, "x<n>" for 48;5;n, "rgb(r,g,b)" for 48;2;r;g;b,
# "def" for 49 or a reset. $null when the SGR sets no background.
function Get-SgrBg([string]$params) {
    if ($params -eq '') { return 'def' }
    $p = $params -split '[;:]'
    $bg = $null
    for ($i = 0; $i -lt $p.Count; $i++) {
        $v = 0; [void][int]::TryParse($p[$i], [ref]$v)
        if ($p[$i] -eq '' -or $v -eq 0) { if ($p[$i] -eq '0' -or $p[$i] -eq '') { $bg = 'def' }; continue }
        if ($v -ge 40 -and $v -le 47) { $bg = "i$($v - 40)" }
        elseif ($v -ge 100 -and $v -le 107) { $bg = "i$($v - 92)" }
        elseif ($v -eq 49) { $bg = 'def' }
        elseif ($v -eq 48 -and $i + 2 -lt $p.Count -and $p[$i + 1] -eq '5') { $bg = "x$($p[$i + 2])"; $i += 2 }
        elseif ($v -eq 48 -and $i + 4 -lt $p.Count -and $p[$i + 1] -eq '2') { $bg = "rgb($($p[$i+2]),$($p[$i+3]),$($p[$i+4]))"; $i += 4 }
        elseif (($v -eq 38 -or $v -eq 58) -and $i + 1 -lt $p.Count) { if ($p[$i + 1] -eq '5') { $i += 2 } elseif ($p[$i + 1] -eq '2') { $i += 4 } }
    }
    return $bg
}
# Default status bg=green in the forms a host may write it, and colour235
# (#262626) in the forms a host may write it.
$GREEN = @('i2', 'x2', 'rgb(0,128,0)', 'rgb(19,161,14)', 'rgb(0,205,0)')
$CONF  = @('x235', 'rgb(38,38,38)')

# Read one capture: every background SGR with the time its bytes arrived.
function Read-Capture([string]$bin, [string]$stampsFile) {
    $bytes = [IO.File]::ReadAllBytes($bin)
    $text = [Text.Encoding]::GetEncoding(28591).GetString($bytes)
    $stamps = @(Get-Content $stampsFile | ForEach-Object { $f = $_ -split ' '; [pscustomobject]@{ Ms = [double]$f[0]; Off = [long]$f[1]; Len = [long]$f[2] } })
    $events = New-Object System.Collections.Generic.List[object]
    $si = 0
    # The cursor row is followed through CUP (ESC [ r ; c H), VPA (ESC [ r d)
    # and line feeds, so every background knows the row it was set on.
    $row = 1
    foreach ($m in [regex]::Matches($text, "\x1b\[([0-9;:?]*)([mHfd])|\n")) {
        if ($m.Value -eq "`n") { $row++; continue }
        $params = $m.Groups[1].Value; $fin = $m.Groups[2].Value
        if ($fin -eq 'H' -or $fin -eq 'f') { $r0 = ($params -split ';')[0]; $row = $(if ($r0 -match '^\d+$') { [int]$r0 } else { 1 }); continue }
        if ($fin -eq 'd') { $row = $(if ($params -match '^\d+$') { [int]$params } else { 1 }); continue }
        $bg = Get-SgrBg $params
        if (-not $bg) { continue }
        while ($si + 1 -lt $stamps.Count -and $stamps[$si + 1].Off -le $m.Index) { $si++ }
        $events.Add([pscustomobject]@{ Ms = $stamps[$si].Ms; Chunk = $si; Bg = $bg; Row = $row })
    }
    [pscustomobject]@{ Bytes = $bytes.Length; Chunks = $stamps.Count; FirstMs = $(if ($stamps.Count) { $stamps[0].Ms } else { -1 }); Events = $events; Stamps = $stamps; Text = $text }
}

function Invoke-Capture([string]$name, [string]$session) {
    $out = Join-Path $work "$name.bin"
    $env:CONPTYCAP_STAMPS = "$out.stamps"
    $env:CONPTYCAP_DRAIN_MS = "4000"
    $p = Start-Process -FilePath $cap -ArgumentList @($out, "120", "30", "$PtyFlags", "`"$Bin`" new-session -s $session") -PassThru -WindowStyle Hidden
    $p.WaitForExit(30000) | Out-Null
    Remove-Item Env:CONPTYCAP_STAMPS, Env:CONPTYCAP_DRAIN_MS -EA SilentlyContinue
    $r = Read-Capture $out "$out.stamps"
    $firstGreen = @($r.Events | Where-Object { $GREEN -contains $_.Bg } | Select-Object -First 1)
    $firstConf  = @($r.Events | Where-Object { $CONF -contains $_.Bg } | Select-Object -First 1)
    $greenBefore = @($r.Events | Where-Object { ($GREEN -contains $_.Bg) -and (($firstConf.Count -eq 0) -or ($_.Ms -lt $firstConf[0].Ms) -or ($_.Chunk -lt $firstConf[0].Chunk)) })
    $greenChunks = @($greenBefore | Select-Object -ExpandProperty Chunk -Unique)
    $distinct = (@($r.Events | Select-Object -ExpandProperty Bg -Unique) -join ' ')
    # A status row frame from psmux is one burst: chunks closer than 8 ms.
    $frames = 0; $last = -1000.0
    foreach ($s in $r.Stamps) { if ($s.Ms - $last -gt 8) { $frames++ }; $last = $s.Ms }
    $o = [pscustomobject]@{
        Name = $name; Bytes = $r.Bytes; Chunks = $r.Chunks; Frames = $frames
        FirstByteMs = $r.FirstMs
        FirstGreenMs = $(if ($firstGreen.Count) { $firstGreen[0].Ms } else { -1 })
        FirstConfMs = $(if ($firstConf.Count) { $firstConf[0].Ms } else { -1 })
        # The first status line drawn at all, in either colour.
        FirstFrameMs = @(@($firstGreen + $firstConf) | ForEach-Object { $_.Ms } | Sort-Object | Select-Object -First 1)[0]
        GreenChunks = $greenChunks.Count
        GreenFrames = 0
        Backgrounds = $distinct
        Early = (($r.Events | Select-Object -First 16 | ForEach-Object { "$($_.Ms)ms:r$($_.Row):$($_.Bg)" }) -join ' ')
        StatusFirst = (@($r.Events | Where-Object { $_.Row -eq 30 } | Select-Object -First 1 | ForEach-Object { "$($_.Ms)ms:$($_.Bg)" }) -join '')
    }
    if ($greenChunks.Count) {
        $gf = 0; $prev = -1000.0
        foreach ($c in $greenChunks) { $ms = $r.Stamps[$c].Ms; if ($ms - $prev -gt 8) { $gf++ }; $prev = $ms }
        $o.GreenFrames = $gf
    }
    return $o
}
function Show-Capture($o) {
    Write-Host ("    {0}: first byte {1} ms, first green bg {2} ms, first colour235 {3} ms, green before 235: {4} chunks / {5} frames, all frames {6}, bytes {7}" -f `
        $o.Name, $o.FirstByteMs, $o.FirstGreenMs, $o.FirstConfMs, $o.GreenChunks, $o.GreenFrames, $o.Frames, $o.Bytes)
    Write-Host "      backgrounds seen: $($o.Backgrounds)"
    Write-Host "      first backgrounds (ms:row:bg): $($o.Early)"
    Write-Host "      first background on the status row (30): $($o.StatusFirst)"
}
function Get-ServerCmd([string]$session) {
    $spid = (& $Bin display-message -p -t "${session}:" '#{pid}' 2>&1 | Out-String).Trim()
    $proc = Get-CimInstance Win32_Process -Filter "ProcessId=$spid" -EA SilentlyContinue
    return "$($proc.CommandLine)"
}

$cold = @(); $warm = @()
for ($run = 1; $run -le $Runs; $run++) {
    Write-Test "run ${run}: cold start (no server)"
    Stop-AllServers
    $c = Invoke-Capture "cold$run" "cold$run"
    Show-Capture $c
    $cold += $c
    Add-Result "cold ${run}: the status line is drawn with colour235" ($c.FirstConfMs -ge 0) ""
    Add-Result "cold ${run}: no default green background before colour235" ($c.GreenChunks -eq 0) "green chunks=$($c.GreenChunks) frames=$($c.GreenFrames)"

    Write-Test "run ${run}: warm claim"
    # The cold server spawned a warm standby; give it time to come up.
    $ready = $false
    for ($i = 0; $i -lt 60; $i++) {
        if (@(Get-CimInstance Win32_Process -Filter "Name='psmux.exe'" | Where-Object { $_.CommandLine -match '__warm__' }).Count -gt 0) { $ready = $true; break }
        Start-Sleep -Milliseconds 250
    }
    Start-Sleep -Seconds 2
    $w = Invoke-Capture "warm$run" "warm$run"
    $cmd = Get-ServerCmd "warm$run"
    $claimed = $cmd -match '__warm__'
    Write-Host "      warm standby seen=$ready, warm$run server: $cmd"
    Show-Capture $w
    $warm += $w
    Add-Result "warm ${run}: the session claimed the warm standby" $claimed ""
    Add-Result "warm ${run}: the status line is drawn with colour235" ($w.FirstConfMs -ge 0) ""
    Add-Result "warm ${run}: no default green background before colour235" ($w.GreenChunks -eq 0) "green chunks=$($w.GreenChunks) frames=$($w.GreenFrames)"
}

function Get-Median($xs) { $s = @($xs | Sort-Object); if ($s.Count -eq 0) { return -1 }; return $s[[int][Math]::Floor($s.Count / 2)] }
Write-Host "`n  launch to first status frame    (median of $Runs): cold $(Get-Median ($cold | % FirstFrameMs)) ms, warm $(Get-Median ($warm | % FirstFrameMs)) ms"
Write-Host "  launch to first colour235 status (median of $Runs): cold $(Get-Median ($cold | % FirstConfMs)) ms, warm $(Get-Median ($warm | % FirstConfMs)) ms"
Write-Host "  launch to first byte          (median of $Runs): cold $(Get-Median ($cold | % FirstByteMs)) ms, warm $(Get-Median ($warm | % FirstByteMs)) ms"
Write-Host "  TIMING cold_frame=$(($cold | % FirstFrameMs) -join ',') warm_frame=$(($warm | % FirstFrameMs) -join ',') cold_conf=$(($cold | % FirstConfMs) -join ',') warm_conf=$(($warm | % FirstConfMs) -join ',') cold_first=$(($cold | % FirstByteMs) -join ',') warm_first=$(($warm | % FirstByteMs) -join ',')"

Stop-AllServers
if ($null -ne $backup) { Set-Content -Path $confPath -Value $backup -NoNewline } else { Remove-Item $confPath -EA SilentlyContinue }
Write-Host "  captures: $work"
Write-Host "`n  RESULT: $script:pass passed, $script:fail failed"
if ($script:fail -gt 0) { exit 1 } else { exit 0 }
