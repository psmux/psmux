# Issue #1211: a warm standby outlives an upgrade, and new-session turned the
# old build's standby into the new session: `psmux -V` said 3.4.0 while the
# session ran 3.3.8 code (whose if-shell leaves #{pid} unexpanded).
# A client now claims a standby of its own build only.
#
# Another build is played by the standby's .build file: gone (every release
# before the file) or naming another build. PSMUX_OLD_EXE may name a real older
# psmux.exe (3.3.8, 3.4.0); the last part then runs with it.
$ErrorActionPreference = 'Continue'
$PSMUX = if ($env:PSMUX_EXE) { $env:PSMUX_EXE } else { (Get-Command psmux -EA Stop).Source }
$shared = $env:PSMUX_SERVER_MODE -eq 'shared'
$NS = "i1211x$PID"
$TMP = Join-Path ([IO.Path]::GetTempPath()) "psmux-1211-$PID"
New-Item -ItemType Directory -Force "$TMP\home" | Out-Null
$saved = @{}
foreach ($v in 'USERPROFILE', 'HOME', 'PSMUX_DATA_DIR', 'PSMUX_CONFIG_FILE', 'TMUX', 'TMUX_PANE', 'PSMUX_SESSION', 'PSMUX_TARGET_SESSION', 'PSMUX_NO_WARM') { $saved[$v] = [Environment]::GetEnvironmentVariable($v); Remove-Item "Env:$v" -EA SilentlyContinue }
$env:USERPROFILE = "$TMP\home"; $env:HOME = "$TMP\home"; $env:PSMUX_DATA_DIR = "$TMP\data"
$D = $env:PSMUX_DATA_DIR
$WarmBase = "${NS}____warm__"
$script:p = 0; $script:f = 0; $script:opened = @()
function Check($ok, $msg) { if ($ok) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:p++ } else { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:f++ } }
function P { (& $PSMUX -L $NS @args 2>&1 | Out-String).Trim() }
function Get-WarmPid { try { [int](((Get-Content "$D\$WarmBase.pid" -Raw -EA Stop).Trim() -split ':')[0]) } catch { 0 } }
function Wait-Until([scriptblock]$c, [int]$ms = 15000) { $sw = [Diagnostics.Stopwatch]::StartNew(); while ($sw.ElapsedMilliseconds -lt $ms) { if (& $c) { return $true }; Start-Sleep -Milliseconds 100 }; $false }
function Wait-Standby([int]$not = 0) {
    [void](Wait-Until { $w = Get-WarmPid; $w -and $w -ne $not -and (Test-Path "$D\$WarmBase.port") -and (Get-Process -Id $w -EA SilentlyContinue) })
    Start-Sleep -Milliseconds 700
    Get-WarmPid
}
function Gone([int]$id) { Wait-Until { -not (Get-Process -Id $id -EA SilentlyContinue) } 5000 }
# A live standby writes its true build back every 5 s, so the file is changed
# right after one such write, which leaves the change in place for the claim.
function Spoil([string]$how) {
    $b = "$D\$WarmBase.build"
    Remove-Item $b -EA SilentlyContinue
    [void](Wait-Until { Test-Path $b } 7000)
    if ($how -eq 'gone') { Remove-Item $b -EA SilentlyContinue }
    else { [IO.File]::WriteAllText($b, "$(Get-WarmPid) psmux 0.0.1 (another build)") }
}
function Session-Pid($s) { P display-message -t $s -p '#{pid}' }
function Send-Tcp($sess, $line) {
    $c = [Net.Sockets.TcpClient]::new('127.0.0.1', [int](Get-Content "$D\${NS}__$sess.port" -Raw)); $s = $c.GetStream(); $s.ReadTimeout = 15000
    $w = [IO.StreamWriter]::new($s); $r = [IO.StreamReader]::new($s)
    $w.Write("AUTH $((Get-Content "$D\${NS}__$sess.key" -Raw).Trim())`n$line`n"); $w.Flush()
    try { $r.ReadToEnd() } catch { '' } finally { $c.Close() }
}
try {
    Write-Host "=== #1211 standby of another build (mode: $(if ($shared) { 'shared' } else { 'default' })) ==="
    P new-session -d -s first | Out-Null
    if ($shared) {
        # One server per namespace: new-session joins it, no standby is claimed.
        P new-session -d -s second | Out-Null
        Check ((Session-Pid first) -eq (Session-Pid second)) 'shared: a second session joins the running server'
        Check (-not (Test-Path "$D\${NS}__second.build")) 'shared: a session has no .build file'
    } else {
        $w0 = Wait-Standby
        $v = (& $PSMUX -V | Select-Object -Last 1).Trim()
        Check ("$(Get-Content "$D\$WarmBase.build" -Raw -EA SilentlyContinue)".Trim() -eq "$w0 $v") "the standby names its build ($v)"
        P new-session -d -s same | Out-Null
        Check ((Session-Pid same) -eq "$w0") 'a standby of this build is claimed, so new-session stays fast'
        Check (-not (Test-Path "$D\${NS}__same.build")) 'the claimed session keeps no .build file'

        foreach ($how in 'gone', 'other') {
            $w = Wait-Standby $w0; Spoil $how
            $out = P new-session -d -s "s$how"
            $sp = Session-Pid "s$how"
            Check ($sp -match '^\d+$' -and $sp -ne "$w") "build file ${how}: new-session runs a server of its own ($sp, standby $w) $out"
            Check (Gone $w) "build file ${how}: the other build's standby ended"
            $w0 = $w
            $n = Wait-Standby $w
            Check ($n -ne $w -and "$(Get-Content "$D\$WarmBase.build" -Raw -EA SilentlyContinue)".Trim() -eq "$n $v") "build file ${how}: a standby of this build took its place"
        }

        $w = Wait-Standby $w0; Spoil 'gone'
        [void](Send-Tcp first 'new-session -d -s inner')
        [void](Wait-Until { (Session-Pid inner) -match '^\d+$' })
        $sp = Session-Pid inner
        Check ($sp -match '^\d+$' -and $sp -ne "$w") "new-session run by a server does not claim it either ($sp, standby $w)"

        $w = Wait-Standby $w; Spoil 'gone'
        $before = @((P list-sessions -F '#{session_name}') -split '\s+')
        $c = Start-Process $PSMUX -ArgumentList '-L', $NS -PassThru -WindowStyle Minimized; $script:opened += $c.Id
        [void](Wait-Until { @((P list-sessions -F '#{session_name}') -split '\s+' | Where-Object { $_ -notin $before }).Count -gt 0 })
        $new = @((P list-sessions -F '#{session_name}') -split '\s+' | Where-Object { $_ -notin $before })[0]
        $sp = if ($new) { P display-message -t "${new}:" -p '#{pid}' } else { '' }
        Check ($sp -match '^\d+$' -and $sp -ne "$w") "a bare psmux does not claim it either (session '$new' $sp, standby $w)"
        Check ((Wait-Until { (P list-clients) -match '\S' }) -and -not $c.HasExited) 'the bare psmux is attached'
        P kill-server | Out-Null; Start-Sleep -Milliseconds 800

        # start-server: its standby of another build is replaced; one the user
        # already set up (exit-empty off) is the server and stays.
        P start-server | Out-Null; $w = Wait-Standby; Spoil 'gone'
        P start-server ';' set-option -g exit-empty off ';' set-option -g '@mark' kept | Out-Null
        $h = Wait-Standby
        Check ($h -ne $w) "start-server replaces a standby of another build ($w to $h)"
        Check (Test-Path "$D\$WarmBase.held") 'exit-empty off holds the standby'
        Spoil 'gone'
        P new-session -d -s held | Out-Null
        Check ((Session-Pid held) -eq "$h" -and (P show-options -gv '@mark') -eq 'kept') 'a server the user set up is kept, with its options'
        P set-option -g exit-empty on | Out-Null; P kill-server | Out-Null; Start-Sleep -Milliseconds 800

        if ($env:PSMUX_OLD_EXE) {
            & $env:PSMUX_OLD_EXE -L $NS new-session -d -s old | Out-Null; $w = Wait-Standby
            Write-Host "  old server: $(P display-message -t old -p '#{version}')"
            P new-session -d -s fresh | Out-Null
            $sp = Session-Pid fresh
            Check ((P display-message -t fresh -p '#{version}') -eq (($v -split ' ')[1]) -and $sp -ne "$w") 'real old build: the new session runs the new version'
            $cond = "& { if ('#{pid}' -eq '$sp') { exit 0 } else { exit 1 } }"
            Check ((P if-shell -t fresh $cond 'display-message -p YES' 'display-message -p NO') -eq 'YES') "real old build: the issue's #{pid} guard passes"
        }
    }
    Check (-not (Get-ChildItem $D -Filter '*.build' | Where-Object { $_.BaseName -ne $WarmBase })) 'no stray .build file'
} finally {
    P kill-server | Out-Null; Start-Sleep -Milliseconds 700
    foreach ($id in $script:opened) { Stop-Process -Id $id -Force -EA SilentlyContinue }
    foreach ($v in $saved.Keys) { if ($null -ne $saved[$v]) { Set-Item "Env:$v" $saved[$v] } else { Remove-Item "Env:$v" -EA SilentlyContinue } }
    Remove-Item $TMP -Recurse -Force -EA SilentlyContinue
}
Write-Host "`nPassed: $script:p  Failed: $script:f"
exit $script:f
