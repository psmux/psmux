# Issue #1158: default-size is never used, and window-size manual, per window
# changes and value checks differ from tmux.
#
# tmux 3.8 (7f2a35ad):
#   - new-session with no client takes the global default-size, -x/-y replace
#     its parts and become the session's own default-size
#     (cmd-new-session.c:249-280).
#   - a new window no client sizes, and every new window under window-size
#     manual, takes the session's default-size (spawn.c:192, resize.c:284-340).
#   - each window keeps its own manual size, from window_create or
#     resize-window (window.c:433-434, cmd-resize-window.c:109-112), and
#     manual returns to it (resize.c:147-149).
#   - every set-option and set-option -u recalculates sizes
#     (cmd-set-option.c:199, :382, options.c:1471).
#   - window-size is a choice (`unknown value: X`, options.c:1238-1254) and
#     default-size has the pattern [0-9]*x[0-9]* (`value is invalid: X`,
#     options-table.c:805-811, options.c:1195-1198).
# psmux keeps 120x30 as the default of default-size.
#
# Clients are protocol clients that send `client-size`. Isolation: private
# USERPROFILE, PSMUX_DATA_DIR and config, a unique -L namespace per case,
# cleanup by `-L <ns> kill-server` only. Set PSMUX_TEST_BIN to test another
# binary.

$ErrorActionPreference = "Continue"
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$script:TestsPassed = 0; $script:TestsFailed = 0

function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Head($msg) { Write-Host "`n--- $msg ---" -ForegroundColor Yellow }
function Write-Info($msg) { Write-Host "  [INFO] $msg" -ForegroundColor DarkGray }
function Check($ok, $pass, $fail) { if ($ok) { Write-Pass $pass } else { Write-Fail $fail } }

Write-Host "binary: $PSMUX" -ForegroundColor Cyan
Get-ChildItem Env: | Where-Object Name -match '^(PSMUX_|TMUX)|^NO_COLOR$|^SHELL$' | ForEach-Object { Remove-Item "Env:$($_.Name)" }
$savedProfile = $env:USERPROFILE
$TAG  = [guid]::NewGuid().ToString('N').Substring(0, 6)
$root = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_dsize_" + $TAG)
New-Item -ItemType Directory -Force (Join-Path $root 'data') | Out-Null
$env:USERPROFILE = $root
$env:PSMUX_DATA_DIR = Join-Path $root 'data'
$emptyConf = Join-Path $root 'empty.conf'
$sizeConf = Join-Path $root 'size.conf'
'' | Set-Content $emptyConf
'set -g default-size 100x40' | Set-Content $sizeConf
$env:PSMUX_CONFIG_FILE = $emptyConf

$namespaces = New-Object System.Collections.Generic.List[string]
$clients = New-Object System.Collections.Generic.List[object]
function New-Ns($name) { $ns = "tds$name$TAG"; $namespaces.Add($ns); $ns }
function Wait-Session($ns, $name) {
    for ($i = 0; $i -lt 50; $i++) {
        & $PSMUX -L $ns has-session -t $name 2>$null
        if ($LASTEXITCODE -eq 0) { return $true }
        Start-Sleep -Milliseconds 200
    }
    $false
}
function Size($ns, $target) {
    (& $PSMUX -L $ns display -p -t $target '#{window_width}x#{window_height}' 2>&1 | Out-String).Trim()
}
# Poll until the window has the expected size (sizes settle in the server
# loop), then return what it has.
function Wait-Size($ns, $target, $want) {
    $got = ''
    for ($i = 0; $i -lt 20; $i++) {
        $got = Size $ns $target
        if ($got -eq $want) { break }
        Start-Sleep -Milliseconds 150
    }
    $got
}
function New-Client($ns, $session, $w, $h) {
    $pf = Get-ChildItem -Recurse -Force $root -Filter "${ns}__$session.port" | Select-Object -First 1
    $kf = Join-Path $pf.DirectoryName "${ns}__$session.key"
    $c = New-Object System.Net.Sockets.TcpClient
    $c.Connect('127.0.0.1', [int](Get-Content $pf.FullName -Raw).Trim())
    $st = $c.GetStream()
    $sw = New-Object System.IO.StreamWriter($st, (New-Object System.Text.UTF8Encoding($false)))
    $sw.AutoFlush = $true
    $sr = New-Object System.IO.StreamReader($st)
    $sw.WriteLine("AUTH " + (Get-Content $kf -Raw).Trim()); $null = $sr.ReadLine()
    $sw.WriteLine('PERSISTENT'); $sw.WriteLine('client-attach'); $sw.WriteLine("client-size $w $h")
    $null = $st.CopyToAsync([IO.Stream]::Null)
    $clients.Add($c)
    $c
}

try {
    Write-Head "1. new-session -d without -x/-y: psmux's 120x30, shown as default-size"
    $ns = New-Ns a
    & $PSMUX -L $ns new-session -d -s a
    if (Wait-Session $ns a) {
        $v = (& $PSMUX -L $ns show -gv default-size 2>&1 | Out-String).Trim()
        Check ($v -eq '120x30') "show -gv default-size is 120x30" "show -gv default-size gave [$v]"
        $s = Size $ns a
        Check ($s -eq '120x30') "session is 120x30" "session is [$s]"
    } else { Write-Fail "session a never appeared" }

    Write-Head "2. set -g default-size in the config sizes new-session -d and new-window"
    $env:PSMUX_CONFIG_FILE = $sizeConf
    $ns = New-Ns b
    & $PSMUX -L $ns new-session -d -s b
    if (Wait-Session $ns b) {
        $s = Size $ns b
        Check ($s -eq '100x40') "session is 100x40" "session is [$s]"
        & $PSMUX -L $ns new-window -t b: | Out-Null
        $s = Wait-Size $ns b '100x40'
        Check ($s -eq '100x40') "new window is 100x40" "new window is [$s]"
        # The next new-session -d claims the standby the first one started.
        & $PSMUX -L $ns new-session -d -s b2
        if (Wait-Session $ns b2) {
            $s = Wait-Size $ns b2 '100x40'
            Check ($s -eq '100x40') "second session (a claimed standby) is 100x40" "second session is [$s]"
        } else { Write-Fail "session b2 never appeared" }
    } else { Write-Fail "session b never appeared" }

    Write-Head "3. -x/-y replace parts of default-size and become the session's own value"
    $ns = New-Ns c
    & $PSMUX -L $ns new-session -d -s c -x 90
    if (Wait-Session $ns c) {
        $s = Size $ns c
        Check ($s -eq '90x40') "new-session -x 90 under 100x40 is 90x40" "session is [$s]"
        $v = (& $PSMUX -L $ns show -v -t c default-size 2>&1 | Out-String).Trim()
        Check ($v -eq '90x40') "show -v -t c default-size is 90x40" "show -v -t c default-size gave [$v]"
        $g = (& $PSMUX -L $ns show -gv default-size 2>&1 | Out-String).Trim()
        Check ($g -eq '100x40') "the global value stays 100x40" "the global value is [$g]"
        & $PSMUX -L $ns new-window -t c: | Out-Null
        $s = Wait-Size $ns c '90x40'
        Check ($s -eq '90x40') "new window is 90x40" "new window is [$s]"
    } else { Write-Fail "session c never appeared" }
    $env:PSMUX_CONFIG_FILE = $emptyConf

    Write-Head "4. set -t default-size sizes the next new window"
    $ns = New-Ns d
    & $PSMUX -L $ns new-session -d -s d
    if (Wait-Session $ns d) {
        & $PSMUX -L $ns set -t d default-size 90x30
        & $PSMUX -L $ns new-window -t d: | Out-Null
        $s = Wait-Size $ns d '90x30'
        Check ($s -eq '90x30') "new window is 90x30" "new window is [$s]"
        $out = (& $PSMUX -L $ns set -g default-size abc 2>&1 | Out-String).Trim()
        $rc = $LASTEXITCODE
        $v = (& $PSMUX -L $ns show -gv default-size 2>&1 | Out-String).Trim()
        Check ($rc -ne 0 -and $out -match 'value is invalid: abc' -and $v -eq '120x30') "set -g default-size abc is refused" "rc=$rc out=[$out] value=[$v]"
    } else { Write-Fail "session d never appeared" }

    Write-Head "5. held claim: start-server ; new-session -x -y leaves window-size alone"
    $ns = New-Ns e
    & $PSMUX -L $ns start-server ';' new-session -d -s pi -x 200 -y 50
    if (Wait-Session $ns pi) {
        $s = Wait-Size $ns pi '200x50'
        Check ($s -eq '200x50') "session is 200x50" "session is [$s]"
        $v = (& $PSMUX -L $ns show -wv -t pi: window-size 2>&1 | Out-String).Trim()
        Check ($v -ne 'manual') "window 0 is not turned to manual ([$v])" "window 0 window-size is [$v]"
        $d = (& $PSMUX -L $ns show -v -t pi default-size 2>&1 | Out-String).Trim()
        Check ($d -eq '200x50') "the session's default-size is 200x50" "the session's default-size is [$d]"
    } else { Write-Fail "session pi never appeared" }

    Write-Head "6. window-size manual: new windows take default-size, not the clients"
    $ns = New-Ns f
    & $PSMUX -L $ns new-session -d -s s
    if (Wait-Session $ns s) {
        $null = New-Client $ns s 100 30
        $null = New-Client $ns s 60 20
        $s = Wait-Size $ns s '60x20'
        Write-Info "with two clients (latest 60x20): $s"
        & $PSMUX -L $ns set -g window-size manual
        & $PSMUX -L $ns new-window -t s: | Out-Null
        $s = Wait-Size $ns s '120x30'
        Check ($s -eq '120x30') "manual: new window is default-size 120x30" "manual: new window is [$s]"
        & $PSMUX -L $ns set -g default-size 90x25
        & $PSMUX -L $ns new-window -t s: | Out-Null
        $s = Wait-Size $ns s '90x25'
        Check ($s -eq '90x25') "manual, default-size 90x25: new window is 90x25" "new window is [$s]"
    } else { Write-Fail "session s never appeared" }

    Write-Head "7. manual returns a window to its own manual size; per window writes resize now"
    $ns = New-Ns g
    & $PSMUX -L $ns new-session -d -s s
    if (Wait-Session $ns s) {
        & $PSMUX -L $ns set -g default-size 90x25
        $null = New-Client $ns s 60 20
        $s = Wait-Size $ns s '60x20'
        Check ($s -eq '60x20') "client 60x20 sizes the window" "window is [$s]"
        & $PSMUX -L $ns set -g window-size manual
        $s = Wait-Size $ns s '120x30'
        Check ($s -eq '120x30') "set -g window-size manual: back to the size it was made at" "window is [$s]"
        & $PSMUX -L $ns set -g window-size latest
        $s = Wait-Size $ns s '60x20'
        Check ($s -eq '60x20') "set -g window-size latest: the client's size" "window is [$s]"
        & $PSMUX -L $ns resize-window -t s: -x 70 -y 22
        $s = Wait-Size $ns s '70x22'
        Check ($s -eq '70x22') "resize-window -x 70 -y 22" "window is [$s]"
        & $PSMUX -L $ns set -w -t s: window-size latest
        $s = Wait-Size $ns s '60x20'
        Check ($s -eq '60x20') "set -w -t s: window-size latest resizes at once" "window is [$s]"
        & $PSMUX -L $ns set -w -t s: window-size manual
        $s = Wait-Size $ns s '70x22'
        Check ($s -eq '70x22') "set -w -t s: window-size manual: the resize-window size" "window is [$s]"
        & $PSMUX -L $ns set -w -t s: -u window-size
        $s = Wait-Size $ns s '60x20'
        Check ($s -eq '60x20') "set -w -u window-size resizes at once" "window is [$s]"
        & $PSMUX -L $ns setw -t s: window-size manual
        $s = Wait-Size $ns s '70x22'
        Check ($s -eq '70x22') "setw window-size manual resizes at once" "window is [$s]"
    } else { Write-Fail "session s never appeared" }

    Write-Head "8. window-size takes only largest, smallest, manual, latest"
    $ns = New-Ns h
    & $PSMUX -L $ns new-session -d -s s
    if (Wait-Session $ns s) {
        $bad = Join-Path $root 'bad.conf'
        'set -g window-size bogus2' | Set-Content $bad
        $routes = @(
            @{ name = 'set -g';      run = { & $PSMUX -L $ns set -g window-size bogus 2>&1 };          show = { & $PSMUX -L $ns show -gv window-size 2>&1 } },
            @{ name = 'set -w -t';   run = { & $PSMUX -L $ns set -w -t s: window-size bogus 2>&1 };    show = { & $PSMUX -L $ns show -wv -t s: window-size 2>&1 } },
            @{ name = 'setw';        run = { & $PSMUX -L $ns setw window-size bogus 2>&1 };            show = { & $PSMUX -L $ns show -wv -t s: window-size 2>&1 } },
            @{ name = 'source-file'; run = { & $PSMUX -L $ns source-file $bad 2>&1 };                  show = { & $PSMUX -L $ns show -gv window-size 2>&1 } }
        )
        foreach ($r in $routes) {
            $out = (& $r.run | Out-String).Trim()
            $rc = $LASTEXITCODE
            $v = (& $r.show | Out-String).Trim()
            Check ($rc -ne 0 -and $out -match 'unknown value: bogus' -and $v -notmatch 'bogus') "$($r.name) refuses bogus ($out)" "$($r.name): rc=$rc out=[$out] value=[$v]"
        }
    } else { Write-Fail "session s never appeared" }

    Write-Head "9. shared server mode: default-size from the config and set -g, -x into the session's value"
    $env:PSMUX_SERVER_MODE = 'shared'
    $env:PSMUX_CONFIG_FILE = $sizeConf
    $ns = New-Ns i
    & $PSMUX -L $ns new-session -d -s one
    if (Wait-Session $ns one) {
        $s = Size $ns one
        Check ($s -eq '100x40') "shared: first session is 100x40" "first session is [$s]"
        & $PSMUX -L $ns set -g default-size 80x24
        & $PSMUX -L $ns new-session -d -s two
        if (Wait-Session $ns two) {
            $s = Wait-Size $ns two '80x24'
            Check ($s -eq '80x24') "shared: a session after set -g default-size 80x24 is 80x24" "second session is [$s]"
        } else { Write-Fail "session two never appeared" }
        & $PSMUX -L $ns new-session -d -s three -y 33
        if (Wait-Session $ns three) {
            $s = Wait-Size $ns three '80x33'
            Check ($s -eq '80x33') "shared: new-session -y 33 is 80x33" "third session is [$s]"
            $v = (& $PSMUX -L $ns show -v -t three default-size 2>&1 | Out-String).Trim()
            Check ($v -eq '80x33') "shared: the session's default-size is 80x33" "the session's default-size is [$v]"
        } else { Write-Fail "session three never appeared" }
    } else { Write-Fail "session one never appeared" }
    Remove-Item Env:PSMUX_SERVER_MODE
    $env:PSMUX_CONFIG_FILE = $emptyConf
}
finally {
    foreach ($c in $clients) { try { $c.Close() } catch {} }
    foreach ($n in $namespaces) { & $PSMUX -L $n kill-server 2>$null | Out-Null }
    $env:PSMUX_SERVER_MODE = 'shared'
    foreach ($n in $namespaces) { & $PSMUX -L $n kill-server 2>$null | Out-Null }
    Start-Sleep -Milliseconds 500
    Remove-Item Env:PSMUX_SERVER_MODE, Env:PSMUX_DATA_DIR, Env:PSMUX_CONFIG_FILE -ErrorAction SilentlyContinue
    $env:USERPROFILE = $savedProfile
    Remove-Item -Recurse -Force $root -ErrorAction SilentlyContinue
}

Write-Host "`nResults: $script:TestsPassed passed, $script:TestsFailed failed"
exit $script:TestsFailed
