# #798: many servers, each with many sessions, under load.
#
# The owner wants both shapes: one shared server holding many sessions, and
# several such servers side by side. This suite drives three shared -L
# namespaces AT THE SAME TIME, with a default mode (one server per session)
# namespace running alongside, and checks every namespace after each phase:
#   1. 12 concurrent new-session calls (3 sessions in each of 4 namespaces)
#   2. concurrent new-window and split-window in every session
#   3. hooks: a global hook per shared server fires only in that server, a
#      session hook only in its session
#   4. moves inside each shared namespace, all three at once: move-window and
#      join-pane between sessions keep the window/pane id and the process;
#      the default namespace still refuses a cross session move
#   5. a send-keys storm (concurrent, every session) and capture-pane: every
#      pane shows its own markers and none of another namespace (pane ids
#      repeat across servers, %1 exists in every namespace)
#   6. real attached clients in two shared namespaces and the default one at
#      once; list-clients answers per server; a move into the attached session
#      keeps the client
#   7. process count (one server per shared namespace, one per session in the
#      default one) and memory per server
#   8. kill-session in one namespace, then kill-server of one namespace: the
#      others keep their sessions, panes and clients
#   9. the default namespace: no process, no file, `ls` unchanged
#
# Isolation: unique -L names, a private PSMUX_DATA_DIR, own config file,
# cleanup only with `-L <ns> kill-server` and client windows by PID.
# Pass -Exe or set PSMUX_TEST_EXE.
param([string]$Exe = $(if ($env:PSMUX_TEST_EXE) { $env:PSMUX_TEST_EXE } elseif ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }))

$ErrorActionPreference = "Continue"
$script:Passed = 0
$script:Failed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Passed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Failed++ }
function Check($ok, $m, $detail) { if ($ok) { Write-Pass $m } else { Write-Fail "$m ($detail)" } }
$Exe = (Resolve-Path $Exe).Path

$saved = @{ PSMUX_DATA_DIR = $env:PSMUX_DATA_DIR; PSMUX_SERVER_MODE = $env:PSMUX_SERVER_MODE; PSMUX_CONFIG_FILE = $env:PSMUX_CONFIG_FILE; PSMUX_RUN_NOPAUSE = $env:PSMUX_RUN_NOPAUSE }
foreach ($v in 'TMUX', 'TMUX_PANE', 'PSMUX_TARGET_SESSION', 'PSMUX_SESSION_NAME') { Remove-Item "Env:\$v" -EA SilentlyContinue }
Remove-Item Env:\PSMUX_DATA_DIR -EA SilentlyContinue
Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue
$defaultBefore = (& $Exe ls 2>&1 | Out-String).Trim()
$defaultDir = Join-Path $env:USERPROFILE ".psmux"
$defaultFilesBefore = @(Get-ChildItem $defaultDir -File -EA SilentlyContinue | Where-Object { $_.Name -match '\.(port|key|pid)$' } | ForEach-Object Name | Sort-Object) -join ','

$tag = Get-Random
$SH = @("mnA$tag", "mnB$tag", "mnC$tag")   # shared mode
$DF = "mnD$tag"                             # default mode, alongside
$ALL = $SH + @($DF)
$SESS = @('s1', 's2', 's3')
$data = Join-Path $env:TEMP "psmux_mn$tag"
New-Item -ItemType Directory $data -Force | Out-Null
$env:PSMUX_DATA_DIR = $data
$env:PSMUX_RUN_NOPAUSE = "1"
$cfg = Join-Path $data "plain.conf"
Set-Content $cfg "set -g default-shell cmd.exe" -Encoding ASCII
$env:PSMUX_CONFIG_FILE = $cfg

function IsShared($x) { $SH -contains $x }
function SetMode($x) { if (IsShared $x) { $env:PSMUX_SERVER_MODE = "shared" } else { Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue } }
# No declared parameters: a psmux flag such as -s or -t would bind to one.
function Q {
    $x = $args[0]
    $rest = @($args | Select-Object -Skip 1)
    SetMode $x
    & $Exe -L $x @rest 2>&1
}
# Start psmux without waiting, with the namespace's mode in ITS environment
# (the process environment is shared, so concurrent starts cannot use SetMode).
function Spawn([string]$x, [string[]]$argv) {
    $psi = [Diagnostics.ProcessStartInfo]::new($Exe)
    foreach ($a in @('-L', $x) + $argv) { $psi.ArgumentList.Add($a) }
    $psi.UseShellExecute = $false; $psi.RedirectStandardError = $true; $psi.RedirectStandardOutput = $true
    if (IsShared $x) { $psi.Environment['PSMUX_SERVER_MODE'] = 'shared' } else { [void]$psi.Environment.Remove('PSMUX_SERVER_MODE') }
    $p = [Diagnostics.Process]::Start($psi)
    [pscustomobject]@{ P = $p; Ns = $x; Argv = ($argv -join ' '); Out = $p.StandardOutput.ReadToEndAsync(); Err = $p.StandardError.ReadToEndAsync() }
}
# Wait for spawned processes; return the failures as text.
function WaitAll($procs, [int]$ms = 30000) {
    $bad = @()
    foreach ($s in $procs) {
        if (-not $s.P.WaitForExit($ms)) { $bad += "$($s.Ns) $($s.Argv): timeout"; continue }
        $s.P.WaitForExit()
        $e = $s.Err.Result.Trim()
        if ($s.P.ExitCode -ne 0) { $bad += "$($s.Ns) $($s.Argv): rc=$($s.P.ExitCode) $e" }
    }
    $bad
}
function One { ((Q @args) -join '').Trim() }
function Pid($x, $s) { ((Q $x display -p -t "=$s" '#{pid}') -join '').Trim() }
function Sessions($x) { ((Q $x list-sessions -F '#{session_name}') | Sort-Object) -join ',' }
function Has($x, $s) { Q $x has-session -t "=$s" | Out-Null; $LASTEXITCODE -eq 0 }
function Att($x, $s) { ((Q $x display -p -t "=$s" '#{session_attached}') -join '').Trim() }
function Cap($x, $t) { (Q $x capture-pane -p -S -200 -t $t) -join "`n" }
function Wins($x, $s) { ((Q $x list-windows -t "=$s" -F '#{window_index}:#{window_id}:#{window_panes}') -join ' ') }
function WaitFor([scriptblock]$cond, [int]$ms = 8000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $ms) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 100 }
    return $false
}
function ServerPids($x) {
    @(foreach ($s in (Q $x list-sessions -F '#{session_name}')) { Pid $x $s }) | Where-Object { $_ } | Select-Object -Unique
}
function Snapshot($x) {
    $s = Sessions $x
    $w = @(foreach ($n in ($s -split ',')) { if ($n) { "${n}=$(Wins $x $n)" } }) -join ' '
    "$s | $w"
}

$clients = @()
Write-Host "`n=== #798: three shared namespaces and a default one, each with three sessions ===" -ForegroundColor Cyan
try {
    # ---- 1. concurrent creation ----
    Write-Host "`n-- 1. 12 concurrent new-session --" -ForegroundColor Yellow
    $procs = @(foreach ($x in $ALL) { foreach ($s in $SESS) { Spawn $x @('new-session', '-d', '-s', $s, '-x', '120', '-y', '30') } })
    $bad = WaitAll $procs
    Check ($bad.Count -eq 0) "all 12 new-session calls succeed" ($bad -join ' | ')
    foreach ($x in $ALL) {
        Check (WaitFor { (Sessions $x) -eq 's1,s2,s3' }) "$x lists s1,s2,s3" (Sessions $x)
    }
    foreach ($x in $SH) {
        $p = @(ServerPids $x)
        Check ($p.Count -eq 1) "${x}: its three sessions share one server" ($p -join ',')
        Check ((One $x show -sv server-mode) -eq 'shared') "${x}: server-mode answers shared" (One $x show -sv server-mode)
    }
    $pd = @(ServerPids $DF)
    Check ($pd.Count -eq 3) "${DF} (default mode): one server per session" ($pd -join ',')
    $shp = @($SH | ForEach-Object { @(ServerPids $_)[0] })
    Check (@($shp | Select-Object -Unique).Count -eq 3 -and -not ($shp | Where-Object { $pd -contains $_ })) "every namespace has its own servers" (($shp + $pd) -join ',')

    # ---- 2. concurrent build: a window and a split in every session ----
    Write-Host "`n-- 2. concurrent new-window and split-window --" -ForegroundColor Yellow
    $procs = @(foreach ($x in $ALL) { foreach ($s in $SESS) { Spawn $x @('new-window', '-d', '-t', "=${s}:1") } })
    $procs += @(foreach ($x in $ALL) { foreach ($s in $SESS) { Spawn $x @('split-window', '-d', '-t', "=${s}:0") } })
    $bad = WaitAll $procs
    Check ($bad.Count -eq 0) "all 24 new-window / split-window calls succeed" ($bad -join ' | ')
    foreach ($x in $ALL) {
        $okAll = WaitFor { @($SESS | Where-Object { (Wins $x $_) -match '^0:@\d+:2 1:@\d+:1$' }).Count -eq 3 }
        Check $okAll "${x}: every session has window 0 with 2 panes and window 1" (@($SESS | ForEach-Object { "$_=$(Wins $x $_)" }) -join ' ')
    }

    # ---- 3. hooks stay in their server and session ----
    Write-Host "`n-- 3. hooks --" -ForegroundColor Yellow
    for ($i = 0; $i -lt 3; $i++) {
        $x = $SH[$i]
        Q $x set-hook -g after-new-window "set -g @hk_new $x" | Out-Null
        Q $x set-hook -t '=s2' after-split-window "set -g @hk_split s2_$x" | Out-Null
        Q $x set-hook -g window-linked "set -g @hk_linked yes" | Out-Null
    }
    # fire them in all three servers at once
    $procs = @(foreach ($x in $SH) { Spawn $x @('new-window', '-d', '-t', '=s3:7') })
    $bad = WaitAll $procs
    Check ($bad.Count -eq 0) "new-window s3:7 in the three shared servers at once" ($bad -join ' | ')
    foreach ($x in $SH) {
        Check (WaitFor { (One $x show -gv '@hk_new') -eq $x }) "${x}: after-new-window ran its OWN hook" (One $x show -gv '@hk_new')
    }
    foreach ($x in $SH) { Q $x split-window -d -t '=s1:1' | Out-Null }
    Start-Sleep -Milliseconds 500
    foreach ($x in $SH) {
        $v = One $x show -gv '@hk_split'
        Check ($v -notmatch 's2_') "${x}: a split in s1 does not run s2's session hook" $v
    }
    foreach ($x in $SH) { Q $x split-window -d -t '=s2:1' | Out-Null }
    foreach ($x in $SH) {
        Check (WaitFor { (One $x show -gv '@hk_split') -eq "s2_$x" }) "${x}: a split in s2 runs s2's hook" (One $x show -gv '@hk_split')
    }
    $dv = One $DF show -gv '@hk_new' -t '=s1'
    Check ($dv -notmatch 'mn') "the default namespace saw no shared server's hook" $dv

    # ---- 4. moves between sessions, all shared namespaces at once ----
    Write-Host "`n-- 4. moves inside each namespace --" -ForegroundColor Yellow
    $before = @{}
    foreach ($x in $SH) {
        $before[$x] = @{
            wid  = One $x display -p -t '=s1:1' '#{window_id}'
            wpid = One $x display -p -t '=s1:1.0' '#{pane_pid}'
            pid2 = One $x display -p -t '=s3:0.1' '#{pane_id}'
            ppid = One $x display -p -t '=s3:0.1' '#{pane_pid}'
        }
    }
    $procs = @(foreach ($x in $SH) { Spawn $x @('move-window', '-s', '=s1:1', '-t', '=s2:5') })
    $bad = WaitAll $procs
    Check ($bad.Count -eq 0) "move-window s1:1 -> s2:5 in three namespaces at once" ($bad -join ' | ')
    $procs = @(foreach ($x in $SH) { Spawn $x @('join-pane', '-d', '-s', '=s3:0.1', '-t', '=s1:0') })
    $bad = WaitAll $procs
    Check ($bad.Count -eq 0) "join-pane s3:0.1 -> s1:0 in three namespaces at once" ($bad -join ' | ')
    foreach ($x in $SH) {
        $b = $before[$x]
        $wid = One $x display -p -t '=s2:5' '#{window_id}'
        $wp = One $x display -p -t '=s2:5.0' '#{pane_pid}'
        Check ($wid -eq $b.wid -and $wp -eq $b.wpid) "${x}: the moved window keeps its id and its process" "id $($b.wid)->$wid pid $($b.wpid)->$wp"
        Check (-not ((Q $x list-windows -t '=s1' -F '#{window_id}') -contains $b.wid)) "${x}: and is gone from s1" (Wins $x 's1')
        $panes = @(Q $x list-panes -t '=s1:0' -F '#{pane_id}:#{pane_pid}')
        Check ($panes -contains "$($b.pid2):$($b.ppid)") "${x}: the joined pane is in s1:0 with the same id and process" ($panes -join ' ')
        Check ((One $x display -p -t '=s3:0' '#{window_panes}') -eq '1') "${x}: s3:0 has one pane left" (One $x display -p -t '=s3:0' '#{window_panes}')
        Check ((One $x show -gv '@hk_linked') -eq 'yes') "${x}: window-linked fired" (One $x show -gv '@hk_linked')
    }
    $o = (Q $DF move-window -s '=s1:1' -t '=s2:5') -join ' '; $rc = $LASTEXITCODE
    Check ($rc -ne 0 -and (Wins $DF 's1') -match '1:@') "${DF} (default mode) still refuses a cross session move-window" "rc=$rc $o"

    # ---- 5. send-keys storm and capture-pane ----
    Write-Host "`n-- 5. concurrent send-keys and capture-pane --" -ForegroundColor Yellow
    $targets = @()
    foreach ($x in $ALL) {
        foreach ($s in $SESS) {
            # pane ids repeat across servers, and in the default mode also
            # across the sessions of one namespace (each its own server)
            $pid1 = if (IsShared $x) { One $x display -p -t "=${s}:0.0" '#{pane_id}' } else { "=${s}:0.0" }
            $targets += [pscustomobject]@{ Ns = $x; S = $s; Pane = $pid1; Mark = "K_$($x.Substring(0,3))_$s" }
        }
    }
    $procs = @()
    foreach ($t in $targets) { for ($k = 1; $k -le 5; $k++) { $procs += Spawn $t.Ns @('send-keys', '-t', $t.Pane, "echo $($t.Mark)_$k", 'Enter') } }
    $bad = WaitAll $procs 60000
    Check ($bad.Count -eq 0) "$($procs.Count) concurrent send-keys succeed" (($bad | Select-Object -First 5) -join ' | ')
    foreach ($t in $targets) {
        $want = 1..5 | ForEach-Object { "$($t.Mark)_$_" }
        $ok = WaitFor { $c = Cap $t.Ns $t.Pane; @($want | Where-Object { $c -notmatch "(?m)^$_\s*$" }).Count -eq 0 } 15000
        $c = Cap $t.Ns $t.Pane
        $foreign = @($targets | Where-Object { $_.Mark -ne $t.Mark } | Where-Object { $c -match "$($_.Mark)_\d" } | ForEach-Object Mark)
        Check ($ok -and $foreign.Count -eq 0) "$($t.Ns) $($t.S) $($t.Pane) shows its 5 echoes and nothing else's" "ok=$ok foreign=$($foreign -join ',')"
    }
    # the moved pane still answers from its new session
    foreach ($x in $SH) {
        $pane = $before[$x].pid2
        Q $x send-keys -t $pane "echo MOVED_$x" Enter | Out-Null
        Check (WaitFor { (Cap $x $pane) -match "(?m)^MOVED_$x" }) "${x}: the joined pane $pane runs its shell in s1" ""
    }

    # ---- 6. real clients attached in several namespaces at once ----
    Write-Host "`n-- 6. attached clients --" -ForegroundColor Yellow
    $cl = @{}
    foreach ($pair in @(@($SH[0], 's1'), @($SH[1], 's2'), @($DF, 's1'))) {
        $x = $pair[0]; $s = $pair[1]
        SetMode $x
        $cl[$x] = Start-Process -FilePath $Exe -ArgumentList "-L", $x, "attach", "-t", "=$s" -PassThru
        $clients += $cl[$x]
    }
    $okAtt = WaitFor { (Att $SH[0] 's1') -eq '1' -and (Att $SH[1] 's2') -eq '1' -and (Att $DF 's1') -eq '1' } 15000
    Check $okAtt "clients are attached to $($SH[0]):s1, $($SH[1]):s2 and $($DF):s1 at once" "$(Att $SH[0] 's1') $(Att $SH[1] 's2') $(Att $DF 's1')"
    Start-Sleep -Milliseconds 800
    $lc0 = @(Q $SH[0] list-clients -F '#{client_session}')
    $lc1 = @(Q $SH[1] list-clients -F '#{client_session}')
    $lc2 = @(Q $SH[2] list-clients -F '#{client_session}')
    Check (($lc0 -join ',') -eq 's1') "list-clients in $($SH[0]) shows only its client, on s1" ($lc0 -join ',')
    Check (($lc1 -join ',') -eq 's2') "list-clients in $($SH[1]) shows only its client, on s2" ($lc1 -join ',')
    Check ($lc2.Count -eq 0 -or ($lc2 -join '') -eq '') "list-clients in $($SH[2]) shows none" ($lc2 -join ',')
    # a move INTO the attached session, then OUT of it, keeps the client attached
    $x = $SH[1]
    Q $x move-window -s '=s3:7' -t '=s2:8' | Out-Null
    Check ((Wins $x 's2') -match '8:@' -and (Att $x 's2') -eq '1') "${x}: move-window into the attached s2 keeps the client" "$(Wins $x 's2') att=$(Att $x 's2')"
    Q $x move-window -s '=s2:8' -t '=s3:9' | Out-Null
    Check ((Wins $x 's3') -match '9:@' -and (Att $x 's2') -eq '1') "${x}: and moving it out again too" "$(Wins $x 's3') att=$(Att $x 's2')"
    Q $SH[0] switch-client -t '=s3' | Out-Null
    Check (WaitFor { (Att $SH[0] 's3') -eq '1' -and (Att $SH[0] 's1') -eq '0' }) "switch-client in $($SH[0]) moves its client to s3" ""
    Check ((Att $SH[1] 's2') -eq '1' -and (Att $DF 's1') -eq '1') "the clients of $($SH[1]) and $DF do not move" ""

    # ---- 7. process count and memory ----
    Write-Host "`n-- 7. processes and memory --" -ForegroundColor Yellow
    $rows = @()
    foreach ($x in $ALL) {
        $pids = @(ServerPids $x)
        $ws = 0; $pm = 0
        foreach ($p in $pids) { $gp = Get-Process -Id $p -EA SilentlyContinue; if ($gp) { $ws += $gp.WorkingSet64; $pm += $gp.PrivateMemorySize64 } }
        $nw = @(Q $x list-windows -a -F '#{window_id}').Count
        $np = @(Q $x list-panes -a -F '#{pane_id}').Count
        $rows += [pscustomobject]@{ Namespace = $x; Mode = $(if (IsShared $x) { 'shared' } else { 'default' }); Sessions = @((Sessions $x) -split ',').Count; Windows = $nw; Panes = $np; Servers = $pids.Count; WorkingSetMB = [math]::Round($ws / 1MB, 1); PrivateMB = [math]::Round($pm / 1MB, 1) }
    }
    $rows | Format-Table -AutoSize | Out-String | Write-Host
    foreach ($r in $rows) {
        if ($r.Mode -eq 'shared') { Check ($r.Servers -eq 1) "$($r.Namespace): one server for $($r.Sessions) sessions, $($r.Windows) windows, $($r.Panes) panes" "servers=$($r.Servers)" }
        else { Check ($r.Servers -eq $r.Sessions) "$($r.Namespace): one server per session in the default mode" "servers=$($r.Servers) sessions=$($r.Sessions)" }
    }
    $shMean = ($rows | Where-Object Mode -eq 'shared' | Measure-Object PrivateMB -Average).Average
    $dfRow = $rows | Where-Object Mode -eq 'default'
    Write-Host ("  INFO private memory: shared server mean {0:N1} MB for 3 sessions; default mode {1:N1} MB for 3 servers" -f $shMean, $dfRow.PrivateMB)

    # ---- 8. kill-session and kill-server stay inside their namespace ----
    Write-Host "`n-- 8. kill-session / kill-server --" -ForegroundColor Yellow
    $snap = @{}; foreach ($x in $ALL) { $snap[$x] = Snapshot $x }
    Q $SH[2] kill-session -t '=s2' | Out-Null
    Check (WaitFor { -not (Has $SH[2] 's2') }) "kill-session s2 in $($SH[2]) ends it" ""
    Check ((Sessions $SH[2]) -eq 's1,s3') "$($SH[2]) keeps s1 and s3" (Sessions $SH[2])
    foreach ($x in @($SH[0], $SH[1], $DF)) { Check ((Snapshot $x) -eq $snap[$x]) "${x}: sessions and windows unchanged" "$($snap[$x]) -> $(Snapshot $x)" }

    $p0 = @(ServerPids $SH[0])[0]
    $snap = @{}; foreach ($x in $ALL) { $snap[$x] = Snapshot $x }
    Q $SH[0] kill-server | Out-Null
    Check (WaitFor { -not (Get-Process -Id $p0 -EA SilentlyContinue) } 10000) "kill-server -L $($SH[0]) ends its one server" ""
    Check (WaitFor { $cl[$SH[0]].HasExited } 10000) "and its attached client exits" ""
    Check (WaitFor { @(Get-ChildItem $data -File | Where-Object { $_.Name -like "$($SH[0])__*" }).Count -eq 0 }) "and its files are gone" (@(Get-ChildItem $data -File | Where-Object { $_.Name -like "$($SH[0])__*" } | ForEach-Object Name) -join ',')
    foreach ($x in @($SH[1], $SH[2], $DF)) { Check ((Snapshot $x) -eq $snap[$x]) "${x}: untouched by the other kill-server" "$($snap[$x]) -> $(Snapshot $x)" }
    Check (-not $cl[$SH[1]].HasExited -and (Att $SH[1] 's2') -eq '1') "$($SH[1])'s client is still attached" ""
    Check (-not $cl[$DF].HasExited -and (Att $DF 's1') -eq '1') "${DF}'s client is still attached" ""
    $t = $targets | Where-Object { $_.Ns -eq $SH[1] -and $_.S -eq 's1' }
    Q $SH[1] send-keys -t $t.Pane "echo AFTER_KILL" Enter | Out-Null
    Check (WaitFor { (Cap $SH[1] $t.Pane) -match '(?m)^AFTER_KILL' }) "$($SH[1]) panes still run" ""

    # restart the killed namespace while the others run
    Q $SH[0] new-session -d -s again -x 100 -y 25 | Out-Null
    $pa = @(ServerPids $SH[0])
    Check ($pa.Count -eq 1 -and $pa[0] -ne $p0 -and (Sessions $SH[0]) -eq 'again') "$($SH[0]) starts a fresh shared server with only the new session" "$($pa -join ',') $(Sessions $SH[0])"
} finally {
    foreach ($c in $clients) { if ($c -and -not $c.HasExited) { Stop-Process -Id $c.Id -Force -EA SilentlyContinue } }
    foreach ($x in $ALL) { Q $x kill-server | Out-Null }
    Start-Sleep -Milliseconds 800
    foreach ($k in $saved.Keys) {
        if ($null -eq $saved[$k]) { Remove-Item "Env:\$k" -EA SilentlyContinue } else { Set-Item "Env:\$k" $saved[$k] }
    }
}

$leftover = @(Get-CimInstance Win32_Process -Filter "Name='psmux.exe'" | Where-Object { $_.CommandLine -match "mn[ABCD]$tag" })
Check ($leftover.Count -eq 0) "no process of this suite is left running" (($leftover | ForEach-Object { "$($_.ProcessId)" }) -join ',')
Remove-Item -Recurse -Force $data -EA SilentlyContinue

$keepData = $env:PSMUX_DATA_DIR; $keepMode = $env:PSMUX_SERVER_MODE
Remove-Item Env:\PSMUX_DATA_DIR -EA SilentlyContinue
Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue
$defaultAfter = (& $Exe ls 2>&1 | Out-String).Trim()
$defaultFilesAfter = @(Get-ChildItem $defaultDir -File -EA SilentlyContinue | Where-Object { $_.Name -match '\.(port|key|pid)$' } | ForEach-Object Name | Sort-Object) -join ','
if ($keepData) { $env:PSMUX_DATA_DIR = $keepData }
if ($keepMode) { $env:PSMUX_SERVER_MODE = $keepMode }
Check ($defaultAfter -eq $defaultBefore) "the default namespace ls is unchanged" "'$defaultBefore' -> '$defaultAfter'"
Check ($defaultFilesAfter -eq $defaultFilesBefore) "no file appeared in the default data directory" "'$defaultFilesBefore' -> '$defaultFilesAfter'"

Write-Host "`n=== Results ===" -ForegroundColor Cyan
Write-Host "  Passed: $($script:Passed)"
Write-Host "  Failed: $($script:Failed)"
exit $script:Failed
