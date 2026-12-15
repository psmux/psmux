# detach-client parity found while stress testing the round 21 detach change.
#
# 1. `detach-client -a -t X` detaches every client BUT X (tmux
#    cmd-detach-client.c: `loop != tc`). psmux excluded only the sending
#    connection, which for a CLI caller is no client, so X was detached too.
# 2. With `destroy-unattached on`, `detach-client -t X` of the session's last
#    client destroys the session, as every other detach does (tmux
#    server_check_unattached). The -t arm skipped that check, so the session
#    stayed alive with no client.
#
# Every client is a REAL attached psmux process in its own visible console,
# started with Start-Process; every pid asserted is the one it returned.
# Run: pwsh -NoProfile -ExecutionPolicy Bypass -File tests\test_detach_all_but_target.ps1
$ErrorActionPreference = "Continue"
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$NS = "detabt$PID"
$script:Pass = 0; $script:Fail = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Pass++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Fail++ }
foreach ($v in 'PSMUX_SESSION_NAME','PSMUX_SESSION','PSMUX_PANE','TMUX','TMUX_PANE','PSMUX_TARGET_SESSION') { Remove-Item "Env:\$v" -EA SilentlyContinue }
$savedNoWarm = $env:PSMUX_NO_WARM; $env:PSMUX_NO_WARM = '1'

function Px { & $PSMUX -L $NS @args 2>&1 | ForEach-Object { "$_" } }
$script:Opened = @()
function Start-Client([string]$sess) {
    $p = Start-Process -FilePath $PSMUX -ArgumentList @('-L', $NS, 'attach', '-t', $sess) -PassThru
    $script:Opened += $p
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt 15000) {
        $row = Px list-clients -F '#{client_pid} #{client_name}' | Where-Object { $_ -like "$($p.Id) *" } | Select-Object -First 1
        if ($row) { return [pscustomobject]@{ P = $p; Name = ($row -split ' ')[1] } }
        Start-Sleep -Milliseconds 100
    }
    throw "client $($p.Id) for $sess never attached"
}
function Wait-Exit($p, [int]$ms = 6000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $ms -and -not $p.HasExited) { Start-Sleep -Milliseconds 50 }
    $p.HasExited
}
function Has-Session($s) { Px has-session -t $s | Out-Null; $LASTEXITCODE -eq 0 }

Write-Host "psmux: $PSMUX ($((& $PSMUX -V) -join ' '))"
try {
    Px new-session -d -s st -x 120 -y 30 | Out-Null
    Start-Sleep -Milliseconds 800

    Write-Host "`n=== detach-client -a -t X keeps X ===" -ForegroundColor Yellow
    for ($round = 1; $round -le 3; $round++) {
        $a = Start-Client 'st'; $b = Start-Client 'st'; $k = Start-Client 'st'
        $out = (Px detach-client -a -t $k.Name) -join ' '
        $aGone = Wait-Exit $a.P; $bGone = Wait-Exit $b.P
        Start-Sleep -Milliseconds 500
        if ($aGone -and $bGone) { Write-Pass "round ${round}: the other two clients exited" } else { Write-Fail "round ${round}: others still running a=$(-not $aGone) b=$(-not $bGone) ($out)" }
        if (-not $k.P.HasExited) { Write-Pass "round ${round}: the client -t names ($($k.Name)) is still running" } else { Write-Fail "round ${round}: -a -t $($k.Name) detached the client it names too" }
        $left = @(Px list-clients -F '#{client_pid}')
        if (($left -join ',') -eq "$($k.P.Id)") { Write-Pass "round ${round}: only $($k.P.Id) is listed" } else { Write-Fail "round ${round}: listed '$($left -join ',')' want '$($k.P.Id)'" }
        Px detach-client -t $k.Name | Out-Null
        if (Wait-Exit $k.P) { Write-Pass "round ${round}: the kept client detaches on its own -t" } else { Write-Fail "round ${round}: kept client did not detach" }
    }

    Write-Host "`n=== -a without -t from the CLI still detaches every client ===" -ForegroundColor Yellow
    $a = Start-Client 'st'; $b = Start-Client 'st'
    Px detach-client -a | Out-Null
    if ($env:PSMUX_SERVER_MODE -eq 'shared') {
        # A shared server is one tmux server: a CLI caller outside any pane
        # has no client of its own, so tmux takes the most recently active
        # client as the target client and -a keeps it (cmd-queue.c:605-606
        # CMD_CLIENT_TFLAG -> cmd_find_client(item, NULL) -> cmd-find.c:1293-1295
        # cmd_find_best_client; cmd-detach-client.c:95-103 `loop != tc`).
        $aGone = Wait-Exit $a.P 3000; $bGone = Wait-Exit $b.P 3000
        if ([int]$aGone + [int]$bGone -eq 1) { Write-Pass "shared: exactly one client exited, the current one stays as in tmux" } else { Write-Fail "shared: a exited=$aGone b exited=$bGone (want exactly one)" }
        Px list-clients -F '#{client_name}' | ForEach-Object { Px detach-client -t $_ | Out-Null }
    } elseif ((Wait-Exit $a.P) -and (Wait-Exit $b.P)) { Write-Pass "both clients exited" } else { Write-Fail "a client survived detach-client -a" }

    Write-Host "`n=== destroy-unattached: detach -t of the last client destroys the session ===" -ForegroundColor Yellow
    for ($round = 1; $round -le 3; $round++) {
        Px new-session -d -s du -x 100 -y 25 | Out-Null
        Px set-option -t du destroy-unattached on | Out-Null
        $c = Start-Client 'du'; $d = Start-Client 'du'
        Px detach-client -t $c.Name | Out-Null
        $cGone = Wait-Exit $c.P
        Start-Sleep -Milliseconds 500
        if ($cGone -and (Has-Session 'du')) { Write-Pass "round ${round}: with a client left the session stays" } else { Write-Fail "round ${round}: first detach exited=$cGone session alive=$(Has-Session 'du')" }
        Px detach-client -t $d.Name | Out-Null
        $dGone = Wait-Exit $d.P
        $sw = [Diagnostics.Stopwatch]::StartNew()
        while ($sw.ElapsedMilliseconds -lt 5000 -and (Has-Session 'du')) { Start-Sleep -Milliseconds 100 }
        if ($dGone) { Write-Pass "round ${round}: the last client exited" } else { Write-Fail "round ${round}: the last client is still running" }
        if (-not (Has-Session 'du')) { Write-Pass "round ${round}: the session went with its last client" } else { Write-Fail "round ${round}: destroy-unattached session survived detach-client -t of its last client"; Px kill-session -t du | Out-Null }
        if (Has-Session 'st') { Write-Pass "round ${round}: the other session is untouched" } else { Write-Fail "round ${round}: session st vanished" }
    }

    Write-Host "`n=== destroy-unattached: an unknown -t destroys nothing (#565 case B) ===" -ForegroundColor Yellow
    Px new-session -d -s du2 -x 100 -y 25 | Out-Null
    Px set-option -t du2 destroy-unattached on | Out-Null
    $o = (Px detach-client -t /dev/pts/1 -s du2) -join ' '
    Start-Sleep -Milliseconds 500
    if (Has-Session 'du2') { Write-Pass "session never attached survives ($o)" } else { Write-Fail "du2 destroyed by a detach that named no client" }
} catch {
    Write-Fail "exception: $_"
} finally {
    foreach ($p in $script:Opened) { if (-not $p.HasExited) { try { $p.Kill() } catch {} } }
    Px kill-server | Out-Null
    $env:PSMUX_NO_WARM = $savedNoWarm
}
Write-Host "`nPassed=$script:Pass Failed=$script:Fail"
exit $script:Fail
