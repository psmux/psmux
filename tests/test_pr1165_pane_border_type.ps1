# PR #1165: pane-border-type separate / rounded, on a REAL attached
# client. The client runs in a pane of an outer psmux server (-L out), so the
# outer capture-pane is exactly what the client drew. Default and shared mode.
param([string]$Modes = 'default,shared')
$ErrorActionPreference = 'Continue'
[Console]::OutputEncoding = [Text.Encoding]::UTF8; $OutputEncoding = [Text.Encoding]::UTF8
"PS $($PSVersionTable.PSVersion)"
$exe = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
"psmux = $exe"; & $exe -V
$root = Join-Path $env:TEMP ("r28t1165-" + [guid]::NewGuid().ToString('N').Substring(0,6))
New-Item -ItemType Directory $root | Out-Null
$script:fail = 0; $script:pass = 0
function Ok($c, $m) { if ($c) { "PASS $m"; $script:pass++ } else { "FAIL $m"; $script:fail++ } }

function Send-Tcp([string]$ns, [string]$sess, [string[]]$cmds) {
    $pf = Get-ChildItem $env:PSMUX_DATA_DIR -Filter "${ns}__$sess.port" -EA SilentlyContinue | Select-Object -First 1
    if (-not $pf) { $pf = Get-ChildItem $env:PSMUX_DATA_DIR -Filter "${ns}__*.port" | Where-Object Name -notmatch 'warm' | Select-Object -First 1 }
    $port = (Get-Content $pf.FullName -Raw).Trim()
    $key  = (Get-Content ($pf.FullName -replace '\.port$','.key') -Raw).Trim()
    foreach ($c in $cmds) {
        $tcp = New-Object System.Net.Sockets.TcpClient
        $tcp.Connect("127.0.0.1", [int]$port)
        $st = $tcp.GetStream(); $st.ReadTimeout = 1500
        $w = New-Object System.IO.StreamWriter($st); $w.AutoFlush = $true; $w.NewLine = "`n"
        $r = New-Object System.IO.StreamReader($st)
        $w.WriteLine("AUTH $key"); $null = $r.ReadLine()
        $w.WriteLine($c)
        try { $null = $r.ReadLine() } catch {}
        Start-Sleep -Milliseconds 120
        $tcp.Close()
    }
}

foreach ($mode in $Modes -split ',') {
    $I = "r28tin$mode" + (Get-Random -Max 9999); $O = "r28tout$mode" + (Get-Random -Max 9999)
    $env:PSMUX_DATA_DIR = Join-Path $root "data-$mode"; New-Item -ItemType Directory $env:PSMUX_DATA_DIR -Force | Out-Null
    $env:USERPROFILE = Join-Path $root "home-$mode"; New-Item -ItemType Directory $env:USERPROFILE -Force | Out-Null
    $env:PSMUX_NO_WARM = '1'
    if ($mode -eq 'shared') { $env:PSMUX_SERVER_MODE = 'shared' } else { Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue }
    "================ mode $mode  inner=$I outer=$O"
    $cfg = Join-Path $root "inner-$mode.conf"
    # A plain tmux style config: nothing psmux only.
    Set-Content $cfg "set -g status off`nset -g mouse on`nset -g pane-border-style fg=blue`nset -g pane-active-border-style fg=green"
    & $exe -L $I -f $cfg new-session -d -s in -x 100 -y 30 2>&1
    Start-Sleep -Milliseconds 1500
    & $exe -L $I split-window -h -t in 2>&1
    & $exe -L $I split-window -v -t in 2>&1
    Start-Sleep -Milliseconds 800

    "-- tmux defaults"
    $def = (& $exe -L $I show-options -gv pane-border-type 2>&1) -join ''
    Ok ($def -eq 'joined') "[$mode] show-options -gv pane-border-type = '$def' (tmux: joined)"
    $bad = (& $exe -L $I set -g pane-border-type boxed 2>&1) -join ' '
    Ok ($bad -match 'unknown value') "[$mode] bad value refused: '$bad'"
    $badl = (& $exe -L $I set -g pane-border-lines rounded 2>&1) -join ' '
    Ok ($badl -eq '') "[$mode] pane-border-lines rounded accepted ('$badl')"
    & $exe -L $I set -g pane-border-lines single 2>&1

    $geoJ = & $exe -L $I list-panes -t in -F '#{pane_index} #{pane_left},#{pane_top} #{pane_width}x#{pane_height} at=#{pane_at_left}#{pane_at_top}#{pane_at_right}#{pane_at_bottom}' 2>&1
    "joined geometry:"; $geoJ

    # Attach a real client inside an outer pane.
    $att = Join-Path $root "attach-$mode.cmd"
    Set-Content $att "@echo off`r`nset TMUX=`r`nset TMUX_PANE=`r`nset PSMUX_SESSION=`r`n`"$exe`" -L $I attach -t in`r`n"
    & $exe -L $O -f NUL new-session -d -s out -x 100 -y 31 "cmd /c $att" 2>&1
    Start-Sleep -Milliseconds 800
    & $exe -L $O set -g status off 2>&1
    Start-Sleep -Milliseconds 2500
    function Cap { & $exe -L $O capture-pane -p -t out 2>&1 }
    function CapE { & $exe -L $O capture-pane -p -e -t out 2>&1 }
    function Count($lines, $ch) { (($lines -join "`n").ToCharArray() | Where-Object { $_ -eq $ch }).Count }

    $c0 = Cap; "--- client, joined (default):"; $c0
    $clients = & $exe -L $I list-clients 2>&1; "clients: $clients"
    Ok (($c0 -join '') -match '│') "[$mode] joined: client draws a shared separator"
    Ok ((Count $c0 '╭') -eq 0 -and (Count $c0 '┌') -eq 0) "[$mode] joined: no box corners"

    "-- separate + rounded"
    & $exe -L $I set -g pane-border-type separate 2>&1
    & $exe -L $I set -g pane-border-lines rounded 2>&1
    Start-Sleep -Milliseconds 1500
    $c1 = Cap; "--- client, separate rounded:"; $c1
    $geoS = & $exe -L $I list-panes -t in -F '#{pane_index} #{pane_left},#{pane_top} #{pane_width}x#{pane_height} at=#{pane_at_left}#{pane_at_top}#{pane_at_right}#{pane_at_bottom}' 2>&1
    "separate geometry:"; $geoS
    Ok ((Count $c1 '╭') -eq 3 -and (Count $c1 '╯') -eq 3) "[$mode] separate: 3 rounded boxes (tl=$(Count $c1 '╭') br=$(Count $c1 '╯'))"
    $wsz = & $exe -L $I display-message -p -t in '#{window_width} #{window_height}' 2>&1; $WW=[int]($wsz -split ' ')[0]; $WH=[int]($wsz -split ' ')[1]; "window $WW x $WH"
    Ok ($c1[0].StartsWith('╭') -and $c1[$WH-1].StartsWith('╰')) "[$mode] separate: window corner boxes on row 0 and the last row"
    # Each pane's content rect: its box's corners must sit at left-1/top-1 and left+w/top+h.
    $geoOk = $true
    foreach ($g in $geoS) {
        if ($g -match '^\d+ (\d+),(\d+) (\d+)x(\d+)') {
            $L=[int]$matches[1]; $T=[int]$matches[2]; $W=[int]$matches[3]; $H=[int]$matches[4]
            try { $tl = $c1[$T-1][$L-1]; $br = $c1[$T+$H][$L+$W] } catch { $tl = "?"; $br = "?" }
            if ($tl -ne '╭' -or $br -ne '╯') { $geoOk = $false; "  pane at $L,$T ${W}x${H} tl='$tl' br='$br'" }
        }
    }
    Ok $geoOk "[$mode] separate: every pane's reported geometry is inside its drawn box"
    $pw = & $exe -L $I display-message -p -t in '#{pane_width}x#{pane_height}' 2>&1
    "active pane size: $pw"

    # Pane content really sits inside the box: print a marker in the active pane.
    & $exe -L $I send-keys -t in 'echo R28MARK' Enter 2>&1
    Start-Sleep -Milliseconds 1500
    $c1b = Cap
    $mk = $c1b | Where-Object { $_ -match 'R28MARK' } | Select-Object -First 1
    $act = & $exe -L $I display-message -p -t in '#{pane_left}' 2>&1
    $col = if ($mk) { $mk.IndexOf('R28MARK') } else { -1 }
    "marker line: '$mk' col=$col active pane_left=$act"
    Ok ($col -ge [int]$act -and $col -gt 0) "[$mode] separate: pane text drawn inside the box (col $col >= pane_left $act)"

    # Active box colour vs inactive.
    $e = CapE
    $e1 = ($e | Select-Object -First 1)
    "row0 with SGR: $($e1 -replace [char]27, '\e')"

    "-- separate-active"
    & $exe -L $I set -g pane-border-type separate-active 2>&1
    Start-Sleep -Milliseconds 1200
    $c2 = Cap; "--- client, separate-active:"; $c2
    Ok ((Count $c2 '╭') -eq 1) "[$mode] separate-active: one box ($(Count $c2 '╭'))"

    "-- zoom"
    & $exe -L $I set -g pane-border-type separate 2>&1
    & $exe -L $I resize-pane -Z -t in 2>&1
    Start-Sleep -Milliseconds 1200
    $c3 = Cap; "--- client, zoomed:"; $c3
    $zg = & $exe -L $I display-message -p -t in '#{window_zoomed_flag} #{pane_left},#{pane_top} #{pane_width}x#{pane_height}' 2>&1
    "zoomed: $zg"
    Ok ((Count $c3 '╭') -eq 1 -and $c3[0].StartsWith('╭') -and $c3[0].TrimEnd().EndsWith('╮')) "[$mode] zoom: one full window box"
    $want = "1 1,1 $($WW-2)x$($WH-2)"; Ok ($zg -eq $want) "[$mode] zoom: zoomed pane geometry '$zg' (want '$want', tmux: content inside the window box)"
    & $exe -L $I resize-pane -Z -t in 2>&1
    Start-Sleep -Milliseconds 1000
    $c3b = Cap
    Ok ((Count $c3b '╭') -eq 3) "[$mode] unzoom: three boxes again"

    "-- resize (outer pane / client size 120x31)"
    & $exe -L $O resize-window -t out -x 120 -y 31 2>&1
    Start-Sleep -Milliseconds 2000
    $c4 = Cap; "--- client after resize:"; $c4
    $geoR = & $exe -L $I list-panes -t in -F '#{pane_index} #{pane_left},#{pane_top} #{pane_width}x#{pane_height}' 2>&1
    "after resize:"; $geoR
    $rOk = ((Count $c4 '╭') -eq 3)
    foreach ($g in $geoR) { if ($g -match '^\d+ (\d+),(\d+) (\d+)x(\d+)') { $L=[int]$matches[1]; $T=[int]$matches[2]; $W=[int]$matches[3]; $H=[int]$matches[4]; try { if ($c4[$T-1][$L-1] -ne '╭' -or $c4[$T+$H][$L+$W] -ne '╯') { $rOk = $false } } catch { $rOk = $false } } }
    Ok $rOk "[$mode] resize: boxes follow the new client size"

    "-- server mouse drag of the vertical divider (+10), joined baseline then separate"
    function Drag-Div([string]$tag) {
        & $exe -L $I select-layout -t in -E 2>&1 | Out-Null
        Start-Sleep -Milliseconds 500
        $before = & $exe -L $I list-panes -t in -F '#{pane_left} #{pane_width}' 2>&1
        $p0 = ($before[0] -split ' '); $div = [int]$p0[0] + [int]$p0[1]
        Send-Tcp $I 'in' @("mouse-down $div 5", "mouse-drag $($div+3) 5", "mouse-drag $($div+7) 5", "mouse-drag $($div+10) 5", "mouse-up $($div+10) 5")
        Start-Sleep -Milliseconds 800
        $after = & $exe -L $I list-panes -t in -F '#{pane_left} #{pane_width}' 2>&1
        $dw = [int](($after[0] -split ' ')[1]) - [int]$p0[1]
        "  $tag before: $($before -join ' | ') (grab col $div)  after: $($after -join ' | ')  moved $dw"
        return $dw
    }
    & $exe -L $I set -g pane-border-type joined 2>&1
    Start-Sleep -Milliseconds 800
    $dj = Drag-Div 'joined'; $dj = $dj[-1]
    & $exe -L $I set -g pane-border-type separate 2>&1
    Start-Sleep -Milliseconds 800
    $ds = Drag-Div 'separate'; $ds = $ds[-1]
    Ok ($ds -eq $dj -and $ds -gt 0) "[$mode] drag on the box edge moved the divider by $ds (joined moves $dj)"
    $c5 = Cap
    Ok ((Count $c5 '╭') -eq 3) "[$mode] drag: still three boxes"

    "-- set -gu restores joined exactly"
    & $exe -L $I set -gu pane-border-type 2>&1
    & $exe -L $I set -g pane-border-lines single 2>&1
    & $exe -L $I select-layout -t in -E 2>&1
    Start-Sleep -Milliseconds 1500
    $c6 = Cap
    Ok ((Count $c6 '╭') -eq 0 -and (Count $c6 '┌') -eq 0) "[$mode] set -gu: no boxes"
    $geoU = & $exe -L $I list-panes -t in -F '#{pane_index} #{pane_left},#{pane_top} #{pane_width}x#{pane_height}' 2>&1
    "after -gu:"; $geoU

    & $exe -L $O kill-server 2>&1
    & $exe -L $I kill-server 2>&1
    Start-Sleep -Milliseconds 800
}
"TOTAL pass=$($script:pass) fail=$($script:fail)"
exit $script:fail




