# Issue #1149 (Hhidysn, analysis by tanaeakihiko):
#
#   tmux -L x start-server ';' new-session -d -s pi -x 200 -y 50
#   tmux -L x new-window -t '=pi:'
#
# made window 1 at 120x29 while window 0 was 200x50. Reproduced on master
# 05764f18 in a VM, 6/6, for `-t =pi:` and a plain new-window alike.
#
# Cause: inside a start-server list, new-session claims the standby whatever
# its flags (#734) and -x/-y were applied afterwards as resize-window, which
# resized window 0 but left the session's area (client_area and
# last_window_area, where every later window is sized from) at the standby's
# 120x30. A cold `new-session -x/-y` puts the size there before the first
# pane. tmux records it as the session's default-size and later windows take
# it.
#
# Isolation: private PSMUX_DATA_DIR and a unique -L namespace per case;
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
foreach ($v in 'PSMUX_SESSION_NAME','PSMUX_SESSION','PSMUX_PANE','TMUX','TMUX_PANE','PSMUX_CONFIG_FILE','PSMUX_TARGET_SESSION','PSMUX_TARGET_FULL','PSMUX_ROUTE_WARM','PSMUX_ROUTE_WARM_PIN','PSMUX_NO_WARM') {
    Set-Item -Path "env:$v" -Value $null
}
$TAG  = [guid]::NewGuid().ToString('N').Substring(0, 6)
$root = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_1149_" + $TAG)
New-Item -ItemType Directory -Force (Join-Path $root 'data') | Out-Null
$env:PSMUX_DATA_DIR = Join-Path $root 'data'

$namespaces = New-Object System.Collections.Generic.List[string]
function New-Ns($name) { $ns = "t1149$name$TAG"; $namespaces.Add($ns); $ns }
function Wait-Session($ns, $name) {
    for ($i = 0; $i -lt 50; $i++) {
        & $PSMUX -L $ns has-session -t $name 2>$null
        if ($LASTEXITCODE -eq 0) { return $true }
        Start-Sleep -Milliseconds 200
    }
    $false
}
# Shared server mode (#798): `start-server` is not served by the shared server
# yet (an empty server with exit-empty off, step 3), so the cases that start
# with a `start-server ;` list (1, 2 and 4) are skipped there with a visible
# line. Case 3, a plain `new-session -x -y`, runs in both modes.
$SharedMode = $env:PSMUX_SERVER_MODE -eq 'shared'
function Skip-List($m) { Write-Host "  [SKIP] ${m}: start-server is not served by the shared server yet (#798 step 3, empty server)" -ForegroundColor DarkYellow }
function Sizes($ns, $s) { @(& $PSMUX -L $ns list-windows -t $s -F '#{window_width}x#{window_height}') }

try {
    $formIx = 0
    foreach ($form in @('=pi:', 'pi:', 'none')) {
        $formIx++
        Write-Head "1. start-server ; new-session -d -s pi -x 200 -y 50, then new-window -t $form"
        if ($SharedMode) { Skip-List "case 1 (-t $form)"; continue }
        $ns = New-Ns ("a$formIx")
        & $PSMUX -L $ns start-server ';' new-session -d -s pi -x 200 -y 50
        if (-not (Wait-Session $ns pi)) { Write-Fail "session pi never appeared"; continue }
        if ($form -eq 'none') { & $PSMUX -L $ns new-window | Out-Null } else { & $PSMUX -L $ns new-window -t $form | Out-Null }
        & $PSMUX -L $ns split-window -h -t pi | Out-Null
        Start-Sleep -Milliseconds 300
        $w = Sizes $ns pi
        Write-Info ("windows: " + ($w -join ' '))
        Check ($w.Count -eq 2 -and $w[0] -eq '200x50') "window 0 is 200x50" "window 0 is [$($w[0])]"
        Check ($w.Count -eq 2 -and $w[1] -eq '200x50') "the new window is 200x50" "the new window is [$($w[1])]"
        $panes = @(& $PSMUX -L $ns list-panes -t pi:1 -F '#{pane_width}x#{pane_height}')
        Check ($panes.Count -eq 2 -and ($panes | ForEach-Object { [int]($_ -split 'x')[1] }) -notcontains 29) "split in the new window is 50 rows ($($panes -join ' '))" "split panes [$($panes -join ' ')]"
    }

    Write-Head "2. -x only inside the list keeps the standby's height, takes the width"
    $ns = New-Ns b
    if ($SharedMode) { Skip-List "case 2" } else {
    & $PSMUX -L $ns start-server ';' new-session -d -s px -x 180
    if (Wait-Session $ns px) {
        & $PSMUX -L $ns new-window -t px: | Out-Null
        $w = Sizes $ns px
        Write-Info ("windows: " + ($w -join ' '))
        Check ($w.Count -eq 2 -and ($w[1] -split 'x')[0] -eq '180') "new window is 180 wide" "new window [$($w[1])]"
    } else { Write-Fail "session px never appeared" }
    }

    Write-Head "3. control: cold new-session -d -x 200 -y 50 (no list) unchanged"
    $ns = New-Ns c
    & $PSMUX -L $ns new-session -d -s cold -x 200 -y 50
    if (Wait-Session $ns cold) {
        & $PSMUX -L $ns new-window -t '=cold:' | Out-Null
        $w = Sizes $ns cold
        Write-Info ("windows: " + ($w -join ' '))
        Check ($w.Count -eq 2 -and $w[0] -eq '200x50' -and $w[1] -eq '200x50') "cold session windows 200x50" "cold session windows [$($w -join ' ')]"
    } else { Write-Fail "session cold never appeared" }

    Write-Head "4. a list without -x/-y keeps the standby's default size for every window"
    $ns = New-Ns d
    if ($SharedMode) { Skip-List "case 4" } else {
    & $PSMUX -L $ns start-server ';' new-session -d -s plain
    if (Wait-Session $ns plain) {
        & $PSMUX -L $ns new-window -t plain: | Out-Null
        $w = Sizes $ns plain
        Write-Info ("windows: " + ($w -join ' '))
        Check ($w.Count -eq 2 -and $w[0] -eq $w[1]) "both windows the same size ($($w -join ' '))" "windows differ [$($w -join ' ')]"
    } else { Write-Fail "session plain never appeared" }
    }
}
finally {
    foreach ($n in $namespaces) { & $PSMUX -L $n kill-server 2>$null | Out-Null }
    Start-Sleep -Milliseconds 500
    Remove-Item -Recurse -Force $root -ErrorAction SilentlyContinue
}

Write-Host "`nResults: $script:TestsPassed passed, $script:TestsFailed failed"
if ($script:TestsFailed -gt 0) { exit 1 } else { exit 0 }
