# #798: session groups made from INSIDE the shared server, and kill-session -g.
#
# Round 20 made `new-session -t` work from the CLI in shared mode; from a key
# binding, the command prompt or a hook it was still refused with
# `not supported in shared server mode yet: new-session -t`. And
# `kill-session -g` killed only the target session.
#
# tmux (cmd-new-session.c, cmd-kill-session.c):
#   * new-session -t A [-s N] from anywhere joins A's group; without -d an
#     attached client switches to the new session
#   * kill-session -g -t S kills every session of S's group; S not grouped:
#     only S; -a wins over -g (kills all but S)
#
# Checks: binding, prompt (with and without -d), hook; kill-session -g from
# the CLI, a binding and a hook; -g on an ungrouped session; a plain
# kill-session of a member; the default mode keeps its behaviour.
#
# Isolation: unique -L names, private PSMUX_DATA_DIR, an empty config, the
# client window by PID, cleanup only with -L <ns> kill-server.
param([string]$Exe = $(if ($env:PSMUX_TEST_EXE) { $env:PSMUX_TEST_EXE } elseif ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }))

$ErrorActionPreference = "Continue"
$script:Passed = 0
$script:Failed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Passed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Failed++ }
function Check($ok, $m, $detail) { if ($ok) { Write-Pass $m } else { Write-Fail "$m ($detail)" } }
$Exe = (Resolve-Path $Exe).Path

$injector = Join-Path $env:TEMP "psmux_shared_group_inside_injector.exe"
if (-not (Test-Path $injector)) {
    $csc = "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
    & $csc /nologo /optimize "/out:$injector" (Join-Path $PSScriptRoot "injector.cs") 2>&1 | Out-Null
}

$saved = @{ PSMUX_DATA_DIR = $env:PSMUX_DATA_DIR; PSMUX_SERVER_MODE = $env:PSMUX_SERVER_MODE; PSMUX_CONFIG_FILE = $env:PSMUX_CONFIG_FILE; PSMUX_RUN_NOPAUSE = $env:PSMUX_RUN_NOPAUSE }
foreach ($v in 'TMUX', 'TMUX_PANE', 'PSMUX_TARGET_SESSION', 'PSMUX_SESSION_NAME') { Remove-Item "Env:\$v" -EA SilentlyContinue }
Remove-Item Env:\PSMUX_DATA_DIR -EA SilentlyContinue
Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue
$defaultBefore = (& $Exe ls 2>&1 | Out-String).Trim()

$tag = Get-Random
$ns = "grpin$tag"; $nsd = "grpinD$tag"
$data = Join-Path $env:TEMP "psmux_$ns"
New-Item -ItemType Directory $data -Force | Out-Null
$env:PSMUX_DATA_DIR = $data
$env:PSMUX_RUN_NOPAUSE = "1"
$cfg = Join-Path $data "c.conf"
Set-Content $cfg "set -g default-shell cmd.exe" -Encoding ASCII
$env:PSMUX_CONFIG_FILE = $cfg
function P { $env:PSMUX_SERVER_MODE = "shared"; & $Exe -L $ns @args 2>&1 }
function D { Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue; & $Exe -L $nsd @args 2>&1 }
function Has($s) { P has-session -t "=$s" | Out-Null; $LASTEXITCODE -eq 0 }
function Att($s) { ((P display -p -t "=$s" '#{session_attached}') -join '').Trim() }
function Grp($s) { ((P display -p -t "=$s" '#{session_group}') -join '').Trim() }
function Sessions { ((P list-sessions -F '#{session_name}') | Sort-Object) -join ',' }
function Msg { ((P display -p -t "=A" '#{client_message}') -join '').Trim() }
function WaitFor([scriptblock]$cond, [int]$ms = 6000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $ms) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 100 }
    return $false
}
function BackToA { if ((Att A) -ne '1') { P switch-client -t '=A' | Out-Null; [void](WaitFor { (Att A) -eq '1' }) } }

Write-Host "`n=== #798: new-session -t from inside the shared server, kill-session -g ===" -ForegroundColor Cyan
$proc = $null
try {
    P new-session -d -s A -x 120 -y 30 | Out-Null
    P new-window -d -t A: -n second | Out-Null
    P new-session -d -s Z -x 120 -y 30 | Out-Null
    Check (WaitFor { (Sessions) -eq 'A,Z' }) "A and Z exist" (Sessions)
    $pa = ((P display -p -t '=A' '#{pid}') -join '').Trim()

    $proc = Start-Process -FilePath $Exe -ArgumentList "-L", $ns, "attach", "-t", "=A" -PassThru
    Check (WaitFor { (Att A) -eq '1' } 10000) "a client is attached to A" "A=$(Att A)"
    Start-Sleep -Milliseconds 800

    Write-Host "`n-- new-session -t from a binding --" -ForegroundColor Yellow
    P bind -n F6 new-session -d -t A -s G1 | Out-Null
    Start-Sleep -Milliseconds 400
    & $injector $proc.Id "{F6}" | Out-Null
    Check (WaitFor { Has G1 }) "a binding's new-session -d -t A -s G1 makes G1" "sessions=$(Sessions) msg=$(Msg)"
    Check ((Grp G1) -eq 'A' -and (Grp A) -eq 'A') "G1 is in A's group" "G1=$(Grp G1) A=$(Grp A)"
    $w = ((P list-windows -t '=G1' -F '#{window_name}') -join ',')
    Check ($w -match 'second') "G1 shows A's windows" $w
    Check (((P display -p -t '=G1' '#{pid}') -join '').Trim() -eq $pa) "in the same shared server" ""
    Check ((Att A) -eq '1') "with -d the client stays in A" "A=$(Att A)"

    Write-Host "`n-- new-session -t from the prompt --" -ForegroundColor Yellow
    & $injector $proc.Id "^b{SLEEP:400}:{SLEEP:300}new-session -d -t A -s G2{ENTER}" | Out-Null
    Check (WaitFor { Has G2 }) "the prompt's new-session -d -t A -s G2 makes G2" "sessions=$(Sessions) msg=$(Msg)"
    Check ((Grp G2) -eq 'A') "G2 is in A's group" (Grp G2)
    & $injector $proc.Id "^b{SLEEP:400}:{SLEEP:300}new-session -t A -s G3{ENTER}" | Out-Null
    Check (WaitFor { Has G3 }) "the prompt's new-session -t A -s G3 makes G3" "sessions=$(Sessions) msg=$(Msg)"
    Check ((Grp G3) -eq 'A') "G3 is in A's group" (Grp G3)
    Check (WaitFor { (Att G3) -eq '1' }) "without -d the client moves to G3" "A=$(Att A) G3=$(Att G3)"
    BackToA

    Write-Host "`n-- new-session -t from a hook --" -ForegroundColor Yellow
    P set-hook -t '=Z' after-rename-window 'new-session -d -t Z -s G4' | Out-Null
    P rename-window -t '=Z:0' zren | Out-Null
    Check (WaitFor { Has G4 }) "a hook's new-session -d -t Z -s G4 makes G4" "sessions=$(Sessions)"
    Check ((Grp G4) -eq 'Z' -and (Grp Z) -eq 'Z') "G4 is in Z's group" "G4=$(Grp G4) Z=$(Grp Z)"
    P set-hook -u -t '=Z' after-rename-window | Out-Null

    $ls = ((P list-sessions -F '#{session_name}:#{session_group_size}') | Sort-Object) -join ','
    Check ($ls -eq 'A:4,G1:4,G2:4,G3:4,G4:2,Z:2') "group sizes are right" $ls

    Write-Host "`n-- kill-session -g --" -ForegroundColor Yellow
    # an ungrouped session: -g kills just it
    P new-session -d -s LONE -x 80 -y 20 | Out-Null
    P kill-session -g -t '=LONE' | Out-Null; $rc = $LASTEXITCODE
    Check ($rc -eq 0 -and (WaitFor { -not (Has LONE) })) "kill-session -g on an ungrouped session kills it" "rc=$rc"
    Check ((Sessions) -eq 'A,G1,G2,G3,G4,Z') "and nothing else" (Sessions)

    # from a binding: the whole of Z's group
    P bind -n F8 kill-session -g -t '=G4' | Out-Null
    Start-Sleep -Milliseconds 400
    & $injector $proc.Id "{F8}" | Out-Null
    Check (WaitFor { -not (Has G4) -and -not (Has Z) }) "a binding's kill-session -g -t G4 ends G4 and Z" "sessions=$(Sessions) msg=$(Msg)"
    Check ((Sessions) -eq 'A,G1,G2,G3') "and leaves A's group" (Sessions)

    $alive = $null -ne (Get-Process -Id $pa -EA SilentlyContinue)
    Check $alive "the shared server is still running" ""

    # CLI -g on a group of three
    P new-session -d -s H -x 80 -y 20 | Out-Null
    P new-session -d -t H -s H2 | Out-Null
    P new-session -d -t H -s H3 | Out-Null
    Check (WaitFor { (Sessions) -eq 'A,G1,G2,G3,H,H2,H3' }) "a new group H,H2,H3" (Sessions)
    P kill-session -g -t '=H2' | Out-Null; $rc = $LASTEXITCODE
    Check ($rc -eq 0 -and (WaitFor { (Sessions) -eq 'A,G1,G2,G3' })) "kill-session -g -t H2 from the CLI ends H, H2 and H3" "rc=$rc $(Sessions)"
    # plain kill-session of a member still ends that member only
    P kill-session -t '=G2' | Out-Null
    Check (WaitFor { (Sessions) -eq 'A,G1,G3' }) "kill-session -t G2 without -g ends G2 only" (Sessions)
    Check ((((P list-sessions -F '#{session_name}:#{session_group_size}') | Sort-Object) -join ',') -eq 'A:3,G1:3,G3:3') "and the group has three members" ""
    # a hook's kill-session -g
    P set-hook -t '=G3' after-rename-window 'kill-session -g' | Out-Null
    P rename-window -t '=G3:0' g3ren | Out-Null
    Check (WaitFor { (Sessions) -eq '' -or -not (Has A) }) "a hook's kill-session -g in G3 ends A, G1 and G3" (Sessions)

    Write-Host "`n-- the default mode is unchanged --" -ForegroundColor Yellow
    D new-session -d -s d1 -x 80 -y 20 | Out-Null
    D new-session -d -s d2 -x 80 -y 20 | Out-Null
    D kill-session -g -t '=d1' | Out-Null; $drc = $LASTEXITCODE
    $dl = ((D list-sessions -F '#{session_name}') | Sort-Object) -join ','
    Check ($drc -eq 0 -and $dl -eq 'd2') "default mode kill-session -g -t d1 ends d1 only" "rc=$drc $dl"
} finally {
    if ($proc -and -not $proc.HasExited) { Stop-Process -Id $proc.Id -Force -EA SilentlyContinue }
    P kill-server | Out-Null
    D kill-server | Out-Null
    Start-Sleep -Milliseconds 500
    foreach ($k in $saved.Keys) {
        if ($null -eq $saved[$k]) { Remove-Item "Env:\$k" -EA SilentlyContinue } else { Set-Item "Env:\$k" $saved[$k] }
    }
    Remove-Item -Recurse -Force $data -EA SilentlyContinue
}

$keepData = $env:PSMUX_DATA_DIR; $keepMode = $env:PSMUX_SERVER_MODE
Remove-Item Env:\PSMUX_DATA_DIR -EA SilentlyContinue
Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue
$defaultAfter = (& $Exe ls 2>&1 | Out-String).Trim()
if ($keepData) { $env:PSMUX_DATA_DIR = $keepData }
if ($keepMode) { $env:PSMUX_SERVER_MODE = $keepMode }
Check ($defaultAfter -eq $defaultBefore) "the default namespace is unchanged" "'$defaultBefore' -> '$defaultAfter'"

Write-Host "`n=== Results ===" -ForegroundColor Cyan
Write-Host "  Passed: $($script:Passed)"
Write-Host "  Failed: $($script:Failed)"
exit $script:Failed
