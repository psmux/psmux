# #798: two shared -L namespaces side by side, each one server holding three
# sessions WITH THE SAME NAMES (s1, s2, s3), with real clients attached in both
# at once. Every client command is checked for cross talk between the two
# servers, since a name only means something inside its own namespace:
#   1. one server per namespace, list-sessions / has-session per namespace
#   2. clients attached to s1 in both namespaces; list-clients per namespace
#   3. switch-client in one namespace (bare, -c and -n) moves only its client
#   4. send-keys / capture-pane: the same target in both lands in its own pane
#   5. detach-client -s, detach-client -a, detach-client -t stay in their namespace
#   6. kill-session -t =s1 in one leaves the other's s1 and its client
#   7. kill-server of one ends its server and its clients only
#   8. the default namespace: ls and data files unchanged
#
# Isolation: unique -L names, a private PSMUX_DATA_DIR, own config file,
# cleanup only with `-L <ns> kill-server` and the client processes it started
# (by PID). Pass -Exe or set PSMUX_TEST_EXE.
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
$A = "tsA$tag"
$B = "tsB$tag"
$data = Join-Path $env:TEMP "psmux_ts$tag"
New-Item -ItemType Directory $data -Force | Out-Null
$env:PSMUX_DATA_DIR = $data
$env:PSMUX_RUN_NOPAUSE = "1"
$env:PSMUX_SERVER_MODE = "shared"
$cfg = Join-Path $data "plain.conf"
Set-Content $cfg "set -g default-shell cmd.exe" -Encoding ASCII
$env:PSMUX_CONFIG_FILE = $cfg

function Q { $x = $args[0]; $rest = @($args | Select-Object -Skip 1); & $Exe -L $x @rest 2>&1 }
function One { ((Q @args) -join '').Trim() }
function Rc { Q @args | Out-Null; $LASTEXITCODE }
function Sessions($x) { ((Q $x list-sessions -F '#{session_name}') | Sort-Object) -join ',' }
function Has($x, $s) { (Rc $x has-session -t "=$s") -eq 0 }
function Att($x, $s) { One $x display -p -t "=$s" '#{session_attached}' }
function Pid($x, $s) { One $x display -p -t "=$s" '#{pid}' }
function ServerPids($x) { @(foreach ($s in (Q $x list-sessions -F '#{session_name}')) { Pid $x $s }) | Where-Object { $_ } | Select-Object -Unique }
# "name=session" for every client of the namespace, sorted
function Clients($x) { (@(Q $x list-clients -F '#{client_name}=#{client_session}') | Where-Object { $_ -match '=' } | Sort-Object) -join ' ' }
function ClientOf($x, $proc) {
    # the client whose pid is the attach process we started
    (@(Q $x list-clients -F '#{client_pid} #{client_name}') | Where-Object { $_ -match "^$($proc.Id) " } | ForEach-Object { ($_ -split ' ', 2)[1] }) | Select-Object -First 1
}
function Cap($x, $t) { (Q $x capture-pane -p -S -100 -t $t) -join "`n" }
function WaitFor([scriptblock]$cond, [int]$ms = 8000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $ms) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 100 }
    return $false
}
function Snapshot($x) {
    $s = Sessions $x
    $w = @(foreach ($n in ($s -split ',')) { if ($n) { "${n}=" + ((Q $x list-windows -t "=$n" -F '#{window_id}') -join '/') } }) -join ' '
    "$s | $w"
}
$clients = @()
function AttachClient($x, $s) {
    $p = Start-Process -FilePath $Exe -ArgumentList "-L", $x, "attach", "-t", "=$s" -PassThru
    $script:clients += $p
    $p
}

Write-Host "`n=== #798: two shared namespaces, three same named sessions each ===" -ForegroundColor Cyan
try {
    # ---- 1. creation ----
    Write-Host "`n-- 1. one server per namespace --" -ForegroundColor Yellow
    foreach ($x in $A, $B) { foreach ($s in 's1', 's2', 's3') { Q $x new-session -d -s $s -x 120 -y 30 | Out-Null } }
    foreach ($x in $A, $B) {
        Check ((Sessions $x) -eq 's1,s2,s3') "${x}: list-sessions shows s1,s2,s3" (Sessions $x)
        Check (@(ServerPids $x).Count -eq 1) "${x}: one server holds the three sessions" ((ServerPids $x) -join ',')
        Check ((One $x show -sv server-mode) -eq 'shared') "${x}: server-mode is shared" (One $x show -sv server-mode)
    }
    $pa = @(ServerPids $A)[0]; $pb = @(ServerPids $B)[0]
    Check ($pa -ne $pb) "the two namespaces have different servers" "$pa $pb"
    Q $A new-session -d -s only_in_a | Out-Null
    Check ((Has $A 'only_in_a') -and -not (Has $B 'only_in_a')) "has-session sees a session only in its own namespace" ""
    Q $A kill-session -t '=only_in_a' | Out-Null
    Check ((Sessions $A) -eq 's1,s2,s3') "${A}: back to s1,s2,s3" (Sessions $A)
    Q $A rename-window -t '=s2:0' 'from_A' | Out-Null
    Check ((One $A display -p -t '=s2:0' '#{window_name}') -eq 'from_A' -and (One $B display -p -t '=s2:0' '#{window_name}') -ne 'from_A') "rename-window -t =s2:0 renames only ${A}'s window" (One $B display -p -t '=s2:0' '#{window_name}')

    # ---- 2. clients attached in both namespaces at once ----
    Write-Host "`n-- 2. attached clients --" -ForegroundColor Yellow
    $ca1 = AttachClient $A 's1'
    $cb1 = AttachClient $B 's1'
    Check (WaitFor { (Att $A 's1') -eq '1' -and (Att $B 's1') -eq '1' } 15000) "a client is attached to s1 in both namespaces" "$(Att $A 's1') $(Att $B 's1')"
    Start-Sleep -Milliseconds 600
    $ca2 = AttachClient $A 's2'
    $cb2 = AttachClient $B 's2'
    Check (WaitFor { (Att $A 's2') -eq '1' -and (Att $B 's2') -eq '1' } 15000) "a second client in each, on s2" "$(Att $A 's2') $(Att $B 's2')"
    Start-Sleep -Milliseconds 600
    $na1 = ClientOf $A $ca1; $na2 = ClientOf $A $ca2; $nb1 = ClientOf $B $cb1; $nb2 = ClientOf $B $cb2
    Check ($na1 -and $na2 -and $nb1 -and $nb2) "every client is found by its pid in its own namespace" "A:$na1,$na2 B:$nb1,$nb2"
    Check (-not (ClientOf $A $cb1) -and -not (ClientOf $B $ca1)) "no client is listed by the other namespace" ""
    $lcA = @(Q $A list-clients -F '#{client_session}' | Sort-Object) -join ','
    $lcB = @(Q $B list-clients -F '#{client_session}' | Sort-Object) -join ','
    Check ($lcA -eq 's1,s2' -and $lcB -eq 's1,s2') "list-clients answers two clients per namespace" "A=$lcA B=$lcB"
    $lcAs1 = @(Q $A list-clients -t '=s1' -F '#{client_name}') -join ','
    Check ($lcAs1 -eq $na1) "list-clients -t =s1 in $A names only its s1 client" "$lcAs1 vs $na1"

    # ---- 3. switch-client ----
    Write-Host "`n-- 3. switch-client --" -ForegroundColor Yellow
    $bBefore = Clients $B
    Q $A switch-client -c $na1 -t '=s3' | Out-Null
    Check (WaitFor { (Att $A 's3') -eq '1' -and (Att $A 's1') -eq '0' }) "switch-client -c in $A moves its s1 client to s3" "s1=$(Att $A 's1') s3=$(Att $A 's3')"
    Check ((Clients $B) -eq $bBefore -and (Att $B 's1') -eq '1' -and (Att $B 's3') -eq '0') "${B}'s clients stay where they were" "$bBefore -> $(Clients $B)"
    Q $B switch-client -c $nb2 -n | Out-Null
    Check (WaitFor { (Att $B 's3') -eq '1' -and (Att $B 's2') -eq '0' }) "switch-client -n in $B moves its s2 client to s3" "s2=$(Att $B 's2') s3=$(Att $B 's3')"
    Check ((Att $A 's2') -eq '1' -and (Att $A 's3') -eq '1' -and (Att $A 's1') -eq '0') "${A}'s clients do not move" "$(Clients $A)"
    Q $B switch-client -c $nb2 -t '=s2' | Out-Null
    Q $A switch-client -c $na1 -t '=s1' | Out-Null
    Check (WaitFor { (Att $A 's1') -eq '1' -and (Att $B 's2') -eq '1' -and (Att $A 's3') -eq '0' -and (Att $B 's3') -eq '0' }) "both clients switch back" "$(Clients $A) | $(Clients $B)"

    # ---- 4. same target, two panes ----
    Write-Host "`n-- 4. send-keys and capture-pane --" -ForegroundColor Yellow
    Q $A send-keys -t '=s3:0.0' "echo MARK_A_$tag" Enter | Out-Null
    Q $B send-keys -t '=s3:0.0' "echo MARK_B_$tag" Enter | Out-Null
    Check (WaitFor { (Cap $A '=s3:0.0') -match "(?m)^MARK_A_$tag" -and (Cap $B '=s3:0.0') -match "(?m)^MARK_B_$tag" }) "each =s3:0.0 runs its own echo" ""
    Check ((Cap $A '=s3:0.0') -notmatch "MARK_B_$tag" -and (Cap $B '=s3:0.0') -notmatch "MARK_A_$tag") "and shows nothing of the other namespace" ""

    # ---- 5. detach-client ----
    Write-Host "`n-- 5. detach-client --" -ForegroundColor Yellow
    $bBefore = Clients $B
    Q $A detach-client -s '=s2' | Out-Null
    Check (WaitFor { $ca2.HasExited } 10000) "detach-client -s =s2 in $A ends its s2 client" "att=$(Att $A 's2')"
    Check ((Att $A 's1') -eq '1' -and -not $ca1.HasExited) "${A}'s s1 client stays" ""
    Check ((Clients $B) -eq $bBefore -and -not $cb2.HasExited -and -not $cb1.HasExited) "${B}'s s2 client (same session name) stays" "$bBefore -> $(Clients $B)"
    $ca3 = AttachClient $A 's2'
    Check (WaitFor { (Att $A 's2') -eq '1' } 15000) "a new client attaches to $A s2" ""
    Start-Sleep -Milliseconds 600
    $na3 = ClientOf $A $ca3
    Q $A detach-client -t $na3 | Out-Null
    Check (WaitFor { $ca3.HasExited } 10000) "detach-client -t <client> in $A ends that client" ""
    Check (-not $ca1.HasExited -and -not $cb1.HasExited -and -not $cb2.HasExited) "every other client stays" ""
    # -a -t: keep one client of B, detach the others of B only
    Q $B detach-client -a -t $nb1 | Out-Null
    Check (WaitFor { $cb2.HasExited } 10000) "detach-client -a -t <s1 client> in $B ends ${B}'s other client" ""
    Check (-not $cb1.HasExited -and (Att $B 's1') -eq '1') "and keeps the named one" ""
    Check (-not $ca1.HasExited -and (Att $A 's1') -eq '1') "${A}'s client is untouched" ""

    # ---- 6. kill-session in one namespace ----
    Write-Host "`n-- 6. kill-session --" -ForegroundColor Yellow
    $snapB = Snapshot $B
    Q $A kill-session -t '=s1' | Out-Null
    Check (WaitFor { -not (Has $A 's1') }) "kill-session -t =s1 in $A ends it" (Sessions $A)
    Check ((Sessions $A) -eq 's2,s3') "${A} keeps s2 and s3" (Sessions $A)
    Check ((Snapshot $B) -eq $snapB -and (Has $B 's1')) "${B} keeps its s1 and every window" "$snapB -> $(Snapshot $B)"
    Check (-not $cb1.HasExited -and (Att $B 's1') -eq '1') "${B}'s client on s1 stays attached" ""
    Check (@(ServerPids $A)[0] -eq $pa) "${A}'s server lives on with the other sessions" ((ServerPids $A) -join ',')
    Start-Sleep -Milliseconds 800
    $aClient = if ($ca1.HasExited) { 'exited' } else { "on $(One $A list-clients -F '#{client_session}')" }
    Write-Host "  INFO ${A}'s s1 client after its session was killed: $aClient (tmux moves it to another session unless detach-on-destroy is on)"

    # ---- 7. kill-server of one namespace ----
    Write-Host "`n-- 7. kill-server --" -ForegroundColor Yellow
    $ca4 = AttachClient $A 's3'
    Check (WaitFor { (Att $A 's3') -eq '1' } 15000) "a client attaches to $A s3" ""
    $snapB = Snapshot $B
    Q $A kill-server | Out-Null
    Check (WaitFor { -not (Get-Process -Id $pa -EA SilentlyContinue) } 10000) "kill-server -L $A ends its one server" ""
    Check (WaitFor { $ca4.HasExited -and $ca1.HasExited } 10000) "and every client of $A exits" ""
    Check (WaitFor { @(Get-ChildItem $data -File | Where-Object { $_.Name -like "${A}__*" }).Count -eq 0 }) "and ${A}'s files are gone" ""
    Check ((Snapshot $B) -eq $snapB -and @(ServerPids $B)[0] -eq $pb) "${B}: same server, sessions and windows" "$snapB -> $(Snapshot $B)"
    Check (-not $cb1.HasExited -and (Att $B 's1') -eq '1') "${B}'s client is still attached" ""
    Q $B send-keys -t '=s1' "echo AFTER_$tag" Enter | Out-Null
    Check (WaitFor { (Cap $B '=s1') -match "(?m)^AFTER_$tag" }) "${B}'s panes still run" ""
    Check ((Rc $A has-session -t '=s3') -ne 0 -and (Rc $A list-sessions) -ne 0) "${A} answers no server now" ""
} finally {
    foreach ($c in $clients) { if ($c -and -not $c.HasExited) { Stop-Process -Id $c.Id -Force -EA SilentlyContinue } }
    foreach ($x in $A, $B) { Q $x kill-server | Out-Null }
    Start-Sleep -Milliseconds 800
    foreach ($k in $saved.Keys) {
        if ($null -eq $saved[$k]) { Remove-Item "Env:\$k" -EA SilentlyContinue } else { Set-Item "Env:\$k" $saved[$k] }
    }
}

$leftover = @(Get-CimInstance Win32_Process -Filter "Name='psmux.exe'" | Where-Object { $_.CommandLine -match "ts[AB]$tag" })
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
