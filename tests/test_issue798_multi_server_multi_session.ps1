# #798: many shared servers, each with many sessions.
#
# The owner asked for both shapes at once: one server holding many sessions
# (PSMUX_SERVER_MODE=shared) AND several such servers side by side. This suite
# goes past test_issue798_multi_namespace_shared.ps1 and measures the edges a
# real user hits:
#   * three shared -L namespaces whose FIRST sessions are all started at the
#     same moment (four concurrent new-session per namespace): exactly one
#     server per namespace, every session present
#   * a namespace switched to shared by its config file (set -s server-mode)
#     next to ones switched by the environment
#   * -S socket paths in shared mode: two paths, each its own server, isolated
#     from each other and from the -L namespaces with the same session names
#   * ls / has-session / attach / kill-session / switch-client per namespace,
#     including attach to a name that only exists in another namespace
#   * a psmux command typed INSIDE a pane (TMUX set, no -L) talks to the
#     pane's own namespace: display-message answers from its server,
#     switch-client moves its own client and not the twin in the other
#     namespace
#   * kill-server -L x leaves every other server, its sessions and files
#   * the default namespace: no process, no file, and `ls` unchanged
#
# Isolation: unique -L names and -S paths, a private PSMUX_DATA_DIR, own config
# files; cleanup only with `-L <ns> kill-server` / `-S <path> kill-server` and
# the client windows by PID. Pass -Exe or set PSMUX_TEST_EXE.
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
$NS = @("msA$tag", "msB$tag", "msC$tag")   # shared by the environment
$NSC = "msK$tag"                            # shared by its config file
$data = Join-Path $env:TEMP "psmux_ms$tag"
New-Item -ItemType Directory $data -Force | Out-Null
$sockDir = Join-Path $data "sock"
New-Item -ItemType Directory $sockDir -Force | Out-Null
$SOCK1 = Join-Path $sockDir "one"; $SOCK2 = Join-Path $sockDir "two"
$env:PSMUX_DATA_DIR = $data
$env:PSMUX_RUN_NOPAUSE = "1"
$cfg = Join-Path $data "plain.conf"
Set-Content $cfg "set -g default-shell cmd.exe" -Encoding ASCII
$cfgShared = Join-Path $data "shared.conf"
Set-Content $cfgShared "set -g default-shell cmd.exe`nset -s server-mode shared" -Encoding ASCII
$env:PSMUX_CONFIG_FILE = $cfg

# Run psmux with a server spec (@('-L', x) or @('-S', p)); shared via the env
# unless the spec is the config namespace.
function Spec($x) { if ($x -like "$sockDir*") { @('-S', $x) } else { @('-L', $x) } }
# No declared parameters: a psmux flag such as -x or -s would bind to one.
function Q {
    $x = $args[0]
    $rest = @($args | Select-Object -Skip 1)
    if ($x -eq $NSC) { Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue; $env:PSMUX_CONFIG_FILE = $cfgShared }
    else { $env:PSMUX_SERVER_MODE = "shared"; $env:PSMUX_CONFIG_FILE = $cfg }
    $sp = Spec $x
    & $Exe @sp @rest 2>&1
}
function Pid($x, $s) { ((Q $x display -p -t "=$s" '#{pid}') -join '').Trim() }
function Sessions($x) { ((Q $x list-sessions -F '#{session_name}') | Sort-Object) -join ',' }
function Has($x, $s) { Q $x has-session -t "=$s" | Out-Null; $LASTEXITCODE -eq 0 }
function Att($x, $s) { ((Q $x display -p -t "=$s" '#{session_attached}') -join '').Trim() }
function Cap($x, $s) { (Q $x capture-pane -p -t "=$s") -join "`n" }
function Mode($x) { ((Q $x show -sv server-mode) -join '').Trim() }
function WaitFor([scriptblock]$cond, [int]$ms = 8000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $ms) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 100 }
    return $false
}
# psmux processes whose command line names this spec and runs a server.
function ServerProcs($x) {
    $needle = if ($x -like "$sockDir*") { [IO.Path]::GetFileName($x) } else { $x }
    @(Get-CimInstance Win32_Process -Filter "Name='psmux.exe'" | Where-Object { $_.CommandLine -match [regex]::Escape($needle) -and $_.CommandLine -match '\bserver\b' })
}

$clients = @()
$all = $NS + @($NSC, $SOCK1, $SOCK2)
Write-Host "`n=== #798: several shared servers, each with several sessions ===" -ForegroundColor Cyan
try {
    # ---- 1. concurrent first starts: 4 new-session at once in each of 3 namespaces ----
    Write-Host "`n-- concurrent first starts --" -ForegroundColor Yellow
    $env:PSMUX_SERVER_MODE = "shared"; $env:PSMUX_CONFIG_FILE = $cfg
    $starts = @()
    foreach ($n1 in $NS) {
        foreach ($s in 'a', 'b', 'c', 'd') {
            $psi = [Diagnostics.ProcessStartInfo]::new($Exe)
            foreach ($a in @('-L', $n1, 'new-session', '-d', '-s', $s, '-x', '100', '-y', '25')) { $psi.ArgumentList.Add($a) }
            $psi.UseShellExecute = $false; $psi.RedirectStandardError = $true; $psi.RedirectStandardOutput = $true
            $starts += [Diagnostics.Process]::Start($psi)
        }
    }
    $codes = @()
    foreach ($p in $starts) { if (-not $p.WaitForExit(30000)) { $codes += 'timeout' } else { $codes += "$($p.ExitCode):$($p.StandardError.ReadToEnd().Trim())" } }
    Check (@($codes | Where-Object { $_ -ne '0:' }).Count -eq 0) "all 12 concurrent new-session calls succeed" ($codes -join ' | ')
    foreach ($n1 in $NS) {
        Check (WaitFor { (Sessions $n1) -eq 'a,b,c,d' }) "$n1 lists exactly a,b,c,d" (Sessions $n1)
        $pids = @('a', 'b', 'c', 'd' | ForEach-Object { Pid $n1 $_ })
        Check ($pids[0] -and @($pids | Select-Object -Unique).Count -eq 1) "${n1}: the four sessions share one server" ($pids -join ',')
        Check ((ServerProcs $n1).Count -eq 1) "${n1}: exactly one server process exists" ((ServerProcs $n1 | ForEach-Object { "$($_.ProcessId)" }) -join ',')
        Check ((Mode $n1) -eq 'shared') "${n1}: show -sv server-mode answers shared" (Mode $n1)
    }
    $spids = @($NS | ForEach-Object { Pid $_ 'a' })
    Check (@($spids | Select-Object -Unique).Count -eq 3) "the three namespaces have three different servers" ($spids -join ',')

    # ---- 2. a namespace made shared by its config file ----
    Write-Host "`n-- config switched namespace --" -ForegroundColor Yellow
    $mk = @(foreach ($s in 'a', 'b', 'k') { $o = (Q $NSC new-session -d -s $s -x 100 -y 25) -join ' '; "${s}=${LASTEXITCODE}:$o" })
    Check (@($mk | Where-Object { $_ -notmatch '^\w+=0:$' }).Count -eq 0) "new-session a,b,k in $NSC succeed" ($mk -join ' | ')
    Check (WaitFor { (Sessions $NSC) -eq 'a,b,k' }) "$NSC lists a,b,k" (Sessions $NSC)
    $kp = @('a', 'b', 'k' | ForEach-Object { Pid $NSC $_ })
    Check ($kp[0] -and @($kp | Select-Object -Unique).Count -eq 1 -and $spids -notcontains $kp[0]) "the config switched namespace runs its own single server" ($kp -join ',')
    Check ((Mode $NSC) -eq 'shared') "and it is in shared mode" (Mode $NSC)

    # ---- 3. -S socket paths ----
    Write-Host "`n-- -S socket paths --" -ForegroundColor Yellow
    $mk = @(foreach ($s in 'a', 'b', 's1only') { $o = (Q $SOCK1 new-session -d -s $s -x 100 -y 25) -join ' '; "${s}=${LASTEXITCODE}:$o" })
    $mk += @(foreach ($s in 'a', 'b', 's2only') { $o = (Q $SOCK2 new-session -d -s $s -x 100 -y 25) -join ' '; "${s}=${LASTEXITCODE}:$o" })
    Check (@($mk | Where-Object { $_ -notmatch '^\w+=0:$' }).Count -eq 0) "new-session in both -S paths succeed" ($mk -join ' | ')
    Check (WaitFor { (Sessions $SOCK1) -eq 'a,b,s1only' }) "-S one lists a,b,s1only" (Sessions $SOCK1)
    Check (WaitFor { (Sessions $SOCK2) -eq 'a,b,s2only' }) "-S two lists a,b,s2only" (Sessions $SOCK2)
    $o1 = @('a', 'b', 's1only' | ForEach-Object { Pid $SOCK1 $_ }); $o2 = @('a', 'b', 's2only' | ForEach-Object { Pid $SOCK2 $_ })
    Check ($o1[0] -and @($o1 | Select-Object -Unique).Count -eq 1) "-S one: one server for its sessions" ($o1 -join ',')
    Check ($o2[0] -and @($o2 | Select-Object -Unique).Count -eq 1) "-S two: one server for its sessions" ($o2 -join ',')
    $every = @($spids) + @($kp[0], $o1[0], $o2[0])
    Check (@($every | Select-Object -Unique).Count -eq 6) "six servers in all, one per namespace or path" ($every -join ',')
    Check (-not (Has $SOCK1 's2only') -and -not (Has $SOCK2 's1only')) "the two paths cannot see each other's sessions" ""
    Check (-not (Has $NS[0] 's1only') -and -not (Has $SOCK1 'd')) "a path and a -L namespace cannot see each other's sessions" ""

    # ---- 4. ls / has-session / attach across namespaces ----
    Write-Host "`n-- names never cross --" -ForegroundColor Yellow
    $nsx = "msNone$tag"
    $o = (Q $nsx ls) -join ' '; $rc = $LASTEXITCODE
    Check ($rc -ne 0) "ls in a namespace with no server fails" "rc=$rc $o"
    Check ((ServerProcs $nsx).Count -eq 0) "and starts nothing" ""
    Check (-not (Has $NS[1] 'k')) "$($NS[1]) cannot find $NSC's k" ""
    $o = (Q $NS[1] attach -t k) -join ' '; $rc = $LASTEXITCODE
    Check ($rc -ne 0) "attach -t k in $($NS[1]) fails (k is only in $NSC)" "rc=$rc $o"
    Check ((Att $NSC 'k') -eq '0') "and $NSC's k gets no client" (Att $NSC 'k')

    # send-keys to the same name in each server reaches only that server
    foreach ($x in $all) { Q $x send-keys -t '=a' "echo MARK_$([IO.Path]::GetFileName($x))" Enter | Out-Null }
    foreach ($x in $all) {
        $me = "MARK_$([IO.Path]::GetFileName($x))"
        $ok = WaitFor { (Cap $x 'a') -match $me }
        $c = Cap $x 'a'
        $others = @($all | Where-Object { $_ -ne $x } | ForEach-Object { "MARK_$([IO.Path]::GetFileName($_))" } | Where-Object { $c -match [regex]::Escape($_) })
        Check ($ok -and $others.Count -eq 0) "a in $([IO.Path]::GetFileName($x)) shows only its own echo" "ok=$ok others=$($others -join ',')"
    }

    # ---- 5. a psmux command typed inside a pane talks to the pane's own server ----
    Write-Host "`n-- commands from inside a pane --" -ForegroundColor Yellow
    $env:PSMUX_SERVER_MODE = "shared"; $env:PSMUX_CONFIG_FILE = $cfg
    $cl0 = Start-Process -FilePath $Exe -ArgumentList "-L", $NS[0], "attach", "-t", "=a" -PassThru
    $cl1 = Start-Process -FilePath $Exe -ArgumentList "-L", $NS[1], "attach", "-t", "=a" -PassThru
    $clients += $cl0, $cl1
    Check (WaitFor { (Att $NS[0] 'a') -eq '1' -and (Att $NS[1] 'a') -eq '1' } 10000) "a client is attached to a in $($NS[0]) and in $($NS[1])" "$(Att $NS[0] 'a') $(Att $NS[1] 'a')"
    Start-Sleep -Milliseconds 800
    # `ls` typed in a pane does not read the namespace from TMUX in either
    # mode (a separate, default mode gap), so the pane asks display-message,
    # which answers from the pane's own session and server.
    $lsOut = Join-Path $data "inner_display.txt"
    Q $NS[0] send-keys -t '=a' -l "`"$Exe`" display -p `"#{session_name} #{pid} #{server-mode}`" > `"$lsOut`" 2>&1" | Out-Null
    Q $NS[0] send-keys -t '=a' Enter | Out-Null
    $want = "a $(Pid $NS[0] 'a') shared"
    Check (WaitFor { ((Get-Content $lsOut -EA SilentlyContinue) -join '').Trim() -eq $want }) "display -p typed in a pane of $($NS[0]) answers from $($NS[0])'s own server" "want '$want' got '$((Get-Content $lsOut -EA SilentlyContinue) -join ' / ')'"
    Q $NS[0] send-keys -t '=a' "`"$Exe`" switch-client -t b" Enter | Out-Null
    Check (WaitFor { (Att $NS[0] 'b') -eq '1' -and (Att $NS[0] 'a') -eq '0' }) "switch-client -t b typed in that pane moves $($NS[0])'s client to b" "a=$(Att $NS[0] 'a') b=$(Att $NS[0] 'b')"
    Check ((Att $NS[1] 'a') -eq '1' -and (Att $NS[1] 'b') -eq '0') "the twin client in $($NS[1]) stays on a" "a=$(Att $NS[1] 'a') b=$(Att $NS[1] 'b')"
    $o = (Q $NS[0] switch-client -t k) -join ' '; $rc = $LASTEXITCODE
    Check ($rc -ne 0 -and (Att $NS[0] 'b') -eq '1') "switch-client -t k (another namespace's session) is refused and the client stays" "rc=$rc $o"

    # ---- 6. kill-session and kill-server stay inside their server ----
    Write-Host "`n-- kill-session / kill-server --" -ForegroundColor Yellow
    Q $NS[2] kill-session -t '=a' | Out-Null
    Check (WaitFor { -not (Has $NS[2] 'a') }) "kill-session -t a in $($NS[2]) ends it" ""
    $aliveA = @($all | Where-Object { $_ -ne $NS[2] } | Where-Object { Has $_ 'a' })
    Check ($aliveA.Count -eq ($all.Count - 1)) "every other server still has its a" "$($aliveA.Count) of $($all.Count - 1)"

    $p2 = Pid $NS[2] 'b'
    Q $NS[2] kill-server | Out-Null
    Check (WaitFor { -not (Get-Process -Id $p2 -EA SilentlyContinue) }) "kill-server -L $($NS[2]) ends its server" ""
    Check (WaitFor { @(Get-ChildItem $data -File | Where-Object { $_.Name -like "$($NS[2])__*" }).Count -eq 0 }) "and removes its files" ""
    foreach ($x in @($NS[0], $NS[1], $NSC, $SOCK1, $SOCK2)) {
        $exp = switch ($x) { $NS[0] { 'a,b,c,d' } $NS[1] { 'a,b,c,d' } $NSC { 'a,b,k' } $SOCK1 { 'a,b,s1only' } $SOCK2 { 'a,b,s2only' } }
        Check ((Sessions $x) -eq $exp) "$([IO.Path]::GetFileName($x)) keeps its sessions" (Sessions $x)
    }
    Check ((Att $NS[0] 'b') -eq '1' -and (Att $NS[1] 'a') -eq '1') "both attached clients are still attached" ""
    $ps1 = Pid $SOCK1 'a'
    Q $SOCK1 kill-server | Out-Null
    Check (WaitFor { -not (Get-Process -Id $ps1 -EA SilentlyContinue) }) "kill-server -S one ends that path's server" ""
    Check ((Sessions $SOCK2) -eq 'a,b,s2only' -and (Sessions $NS[0]) -eq 'a,b,c,d') "-S two and the -L namespaces are untouched" ""

    # ---- 7. restart in a killed namespace while the others run ----
    Q $NS[2] new-session -d -s z -x 100 -y 25 | Out-Null
    $pz = Pid $NS[2] 'z'
    Check ($pz -and $every -notcontains $pz -and (Mode $NS[2]) -eq 'shared') "$($NS[2]) starts a fresh shared server" "pid=$pz"
    Check ((Sessions $NS[2]) -eq 'z') "with only the new session" (Sessions $NS[2])
} finally {
    foreach ($c in $clients) { if ($c -and -not $c.HasExited) { Stop-Process -Id $c.Id -Force -EA SilentlyContinue } }
    foreach ($x in $all) { Q $x kill-server | Out-Null }
    Start-Sleep -Milliseconds 800
    foreach ($k in $saved.Keys) {
        if ($null -eq $saved[$k]) { Remove-Item "Env:\$k" -EA SilentlyContinue } else { Set-Item "Env:\$k" $saved[$k] }
    }
}

$leftover = @($all | ForEach-Object { ServerProcs $_ })
Check ($leftover.Count -eq 0) "no server of this suite is left running" (($leftover | ForEach-Object { "$($_.ProcessId)" }) -join ',')
Remove-Item -Recurse -Force $data -EA SilentlyContinue

$keepData = $env:PSMUX_DATA_DIR; $keepMode = $env:PSMUX_SERVER_MODE
Remove-Item Env:\PSMUX_DATA_DIR -EA SilentlyContinue
Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue
$defaultAfter = (& $Exe ls 2>&1 | Out-String).Trim()
$defaultFilesAfter = @(Get-ChildItem $defaultDir -File -EA SilentlyContinue | Where-Object { $_.Name -match '\.(port|key|pid)$' } | ForEach-Object Name | Sort-Object) -join ','
if ($keepData) { $env:PSMUX_DATA_DIR = $keepData }
if ($keepMode) { $env:PSMUX_SERVER_MODE = $keepMode }
Check ($defaultAfter -eq $defaultBefore) "the default namespace ls is unchanged" "'$defaultBefore' -> '$defaultAfter'"
# Only a NEW file would be this suite's doing. In a sweep an earlier suite's
# default __warm__ standby can end on its own grace timer during this run
# (r27final3: '__warm__.pid' -> ''), which is not a leak of this suite.
$beforeSet = @($defaultFilesBefore -split ',' | Where-Object { $_ })
$appeared = @($defaultFilesAfter -split ',' | Where-Object { $_ -and $beforeSet -notcontains $_ })
Check ($appeared.Count -eq 0) "no file appeared in the default data directory" "'$defaultFilesBefore' -> '$defaultFilesAfter' (new: $($appeared -join ','))"

Write-Host "`n=== Results ===" -ForegroundColor Cyan
Write-Host "  Passed: $($script:Passed)"
Write-Host "  Failed: $($script:Failed)"
exit $script:Failed
