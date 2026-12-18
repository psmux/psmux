# Issue #1147 (Hhidysn, analysis by tanaeakihiko): in
#
#   tmux -L x start-server ';' source-file conf ';' new-session -d
#
# the set-option lines of conf applied but its bind-key lines never
# registered (re-sourcing registered them). Reproduced on master 05764f18 in
# a VM, 6/6: bind-key and set-hook lost, and with another session already in
# the namespace nothing reached the new session at all (all of it landed on
# the other session).
#
# Causes: (1) new-session claims the namespace's standby, and the claim
# reloads the config over a reset of key tables and hooks, wiping what the
# list put there before it; (2) the list's commands before new-session were
# routed to the calling pane's session or the namespace's latest session
# before the standby start-server named. tmux has one server: it loads the
# config when the server starts, then runs the whole list on it.
#
# Isolation: private USERPROFILE (holds the user config), PSMUX_DATA_DIR and a
# unique -L namespace per case; cleanup by `-L <ns> kill-server` only.
# Set PSMUX_TEST_BIN to test a binary that is not on PATH.

$ErrorActionPreference = "Continue"
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$script:TestsPassed = 0; $script:TestsFailed = 0

function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Head($msg) { Write-Host "`n--- $msg ---" -ForegroundColor Yellow }
function Write-Info($msg) { Write-Host "  [INFO] $msg" -ForegroundColor DarkGray }
function Check($ok, $pass, $fail) { if ($ok) { Write-Pass $pass } else { Write-Fail $fail } }

# Shared server mode (#798, PSMUX_SERVER_MODE=shared): the start-server list
# and its held EMPTY server run there too since #798 step 3. Two checks
# differ: in one server `set -g` and `bind` are server wide, so the other
# session of the namespace has the list's writes too (tmux keeps one copy of
# them per server), and there is no warm standby to claim (part 5).
$SharedMode = $env:PSMUX_SERVER_MODE -eq 'shared'

Write-Host "binary: $PSMUX" -ForegroundColor Cyan
foreach ($v in 'PSMUX_SESSION_NAME','PSMUX_SESSION','PSMUX_PANE','TMUX','TMUX_PANE','PSMUX_CONFIG_FILE','PSMUX_TARGET_SESSION','PSMUX_TARGET_FULL','PSMUX_ROUTE_WARM','PSMUX_ROUTE_WARM_PIN','PSMUX_NO_WARM') {
    Set-Item -Path "env:$v" -Value $null
}

$TAG  = [guid]::NewGuid().ToString('N').Substring(0, 6)
$root = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_1147_" + $TAG)
$home1147 = Join-Path $root 'home'
New-Item -ItemType Directory -Force $home1147, (Join-Path $root 'data') | Out-Null
$savedProfile = $env:USERPROFILE
$env:USERPROFILE = $home1147
$env:HOME = $home1147
$env:PSMUX_DATA_DIR = Join-Path $root 'data'
$userConf = Join-Path $home1147 '.psmux.conf'
"set -g status-left CONF_LEFT`nbind-key -n M-c display-message FROM_CONF" | Set-Content $userConf
$listConf = Join-Path $root 'list.conf'
@'
set-option -g @probe hello
bind-key -n M-s display-message "BOUND_OK"
set-hook -g after-new-window 'display-message HOOK_OK'
set -g status-left LIST_LEFT
'@ | Set-Content $listConf

$namespaces = New-Object System.Collections.Generic.List[string]
function New-Ns($name) { $ns = "t1147$name$TAG"; $namespaces.Add($ns); $ns }

function Get-State($ns, $t) {
    [pscustomobject]@{
        probe = ((& $PSMUX -L $ns show-options -gv -t $t '@probe' 2>&1) -join ' ').Trim()
        key   = @(& $PSMUX -L $ns list-keys -t $t 2>&1 | Select-String -SimpleMatch 'M-s').Count
        conf  = @(& $PSMUX -L $ns list-keys -t $t 2>&1 | Select-String -SimpleMatch 'M-c').Count
        hook  = [bool](((& $PSMUX -L $ns show-hooks -g -t $t 2>&1) -join ' ') -match 'HOOK_OK')
        left  = ((& $PSMUX -L $ns show-options -gv -t $t status-left 2>&1) -join ' ').Trim()
    }
}
function Check-All($s, $what) {
    Check ($s.probe -eq 'hello') "$what @probe = hello" "$what @probe = [$($s.probe)]"
    Check ($s.key -ge 1) "$what bind-key M-s registered" "$what bind-key M-s missing"
    Check ($s.hook) "$what set-hook after-new-window present" "$what set-hook missing"
    Check ($s.left -eq 'LIST_LEFT') "$what status-left = LIST_LEFT (list wins over config)" "$what status-left = [$($s.left)]"
    Check ($s.conf -ge 1) "$what config binding M-c still there" "$what config binding M-c missing"
}
function Wait-Session($ns, $name) {
    for ($i = 0; $i -lt 50; $i++) {
        & $PSMUX -L $ns has-session -t $name 2>$null
        if ($LASTEXITCODE -eq 0) { return $true }
        Start-Sleep -Milliseconds 200
    }
    $false
}
function Wait-Standby($ns) {
    $p = Join-Path $env:PSMUX_DATA_DIR "${ns}____warm__.port"
    for ($i = 0; $i -lt 100; $i++) { if (Test-Path $p) { return $true }; Start-Sleep -Milliseconds 200 }
    $false
}

try {
    Write-Head "1. start-server ; source-file ; new-session -d in an empty namespace"
    $ns = New-Ns a
    & $PSMUX -L $ns start-server ';' source-file $listConf ';' new-session -d -s new
    Check ($LASTEXITCODE -eq 0) "list exit 0" "list exit $LASTEXITCODE"
    if (Wait-Session $ns new) { Check-All (Get-State $ns new) "[empty ns]" } else { Write-Fail "session new never appeared" }

    Write-Head "2. the same list with another session already in the namespace"
    $ns = New-Ns b
    & $PSMUX -L $ns new-session -d -s pre
    [void](Wait-Session $ns pre)
    [void](Wait-Standby $ns)
    & $PSMUX -L $ns start-server ';' source-file $listConf ';' new-session -d -s new
    if (Wait-Session $ns new) {
        Check-All (Get-State $ns new) "[pre exists, new]"
        $p = Get-State $ns pre
        if ($SharedMode) {
            Check ($p.key -ge 1 -and $p.probe -eq 'hello') "shared: the other session of the server has the list's server wide writes too (tmux)" "shared: the other session lacks them (key=$($p.key) probe=[$($p.probe)])"
        } else {
            Check ($p.key -eq 0 -and $p.probe -ne 'hello') "the other session did not take the list's commands" "the other session took them (key=$($p.key) probe=[$($p.probe)])"
        }
    } else { Write-Fail "session new never appeared" }

    Write-Head "3. the same list run from inside a psmux pane (run-shell gets TMUX)"
    $ns = New-Ns c
    & $PSMUX -L $ns new-session -d -s pre
    [void](Wait-Session $ns pre)
    [void](Wait-Standby $ns)
    $inner = Join-Path $root 'inner.ps1'
    $marker = Join-Path $root 'inner.done'
    @"
`$env:PSMUX_DATA_DIR = '$($env:PSMUX_DATA_DIR)'
& '$PSMUX' -L $ns start-server ';' source-file '$listConf' ';' new-session -d -s new
"TMUX=[`$env:TMUX] rc=`$LASTEXITCODE" | Set-Content '$marker'
"@ | Set-Content $inner
    & $PSMUX -L $ns run-shell -t pre "pwsh -NoProfile -File `"$inner`""
    for ($i = 0; $i -lt 100 -and -not (Test-Path $marker); $i++) { Start-Sleep -Milliseconds 200 }
    Write-Info ("inner: " + (Get-Content $marker -ErrorAction SilentlyContinue))
    if (Wait-Session $ns new) {
        Check ((Get-Content $marker -Raw) -match 'TMUX=\[.+\]') "the list ran with TMUX set" "TMUX was not set in run-shell"
        Check-All (Get-State $ns new) "[from a pane, new]"
    } else { Write-Fail "session new never appeared" }

    Write-Head "4. held standby: start-server ; set -g exit-empty off ; bind-key, then a separate new-session"
    $ns = New-Ns d
    & $PSMUX -L $ns start-server ';' set -g exit-empty off ';' bind-key -n M-s display-message HELD_OK
    & $PSMUX -L $ns new-session -d -s later
    if (Wait-Session $ns later) {
        $k = @(& $PSMUX -L $ns list-keys -t later | Select-String -SimpleMatch 'M-s').Count
        Check ($k -ge 1) "binding from the start-server list kept by the later claim" "binding lost by the later claim"
    } else { Write-Fail "session later never appeared" }

    Write-Head "5. plain warm claim still reloads a config edited after the standby booted"
    if ($SharedMode) { Write-Info "shared: no warm standby in shared mode yet (#798, the spare pool is a later step)" } else {
    $ns = New-Ns e
    & $PSMUX -L $ns new-session -d -s first
    [void](Wait-Session $ns first)
    Check (Wait-Standby $ns) "standby up" "no standby"
    "set -g status-left CONF_EDITED`nbind-key -n M-c display-message FROM_CONF" | Set-Content $userConf
    & $PSMUX -L $ns new-session -d -s second
    if (Wait-Session $ns second) {
        $l = ((& $PSMUX -L $ns show-options -gv -t second status-left) -join ' ').Trim()
        Check ($l -eq 'CONF_EDITED') "claimed session has the edited config (status-left CONF_EDITED)" "claimed session status-left [$l]"
    } else { Write-Fail "session second never appeared" }
    "set -g status-left CONF_LEFT`nbind-key -n M-c display-message FROM_CONF" | Set-Content $userConf
    }
}
finally {
    foreach ($n in $namespaces) { & $PSMUX -L $n kill-server 2>$null | Out-Null }
    $env:USERPROFILE = $savedProfile
    $env:HOME = $savedProfile
    Start-Sleep -Milliseconds 500
    Remove-Item -Recurse -Force $root -ErrorAction SilentlyContinue
}

Write-Host "`nResults: $script:TestsPassed passed, $script:TestsFailed failed"
if ($script:TestsFailed -gt 0) { exit 1 } else { exit 0 }
