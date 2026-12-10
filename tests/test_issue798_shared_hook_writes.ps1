# #798 round 25: a hook's server wide write reaches every session of a shared
# server, as in tmux (one options table per server).
#
# In the shared mode each session keeps its own copy of the global options,
# hooks, environment and key bindings, and a write typed at the CLI is spread
# to all of them. A write made by a HOOK stayed in the session the hook fired
# in: `set-hook -g after-new-window "set -g @x yes"`, then a new-window in B,
# and `show -gv @x` answered `yes` in B but `invalid option: @x` in A and C.
# tmux 3.4 (WSL) answers `yes` from every session.
#
# Isolation: a unique -L name, a private PSMUX_DATA_DIR and config; cleanup
# with `-L <ns> kill-server` only. Pass -Exe or set PSMUX_TEST_EXE.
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
$tag = Get-Random
$NS = "hw$tag"
$data = Join-Path $env:TEMP "psmux_hw$tag"
New-Item -ItemType Directory $data -Force | Out-Null
$env:PSMUX_DATA_DIR = $data
$env:PSMUX_RUN_NOPAUSE = "1"
$env:PSMUX_SERVER_MODE = "shared"
$cfg = Join-Path $data "hw.conf"
Set-Content $cfg "set -g default-shell cmd.exe" -Encoding ASCII
$env:PSMUX_CONFIG_FILE = $cfg

function Q { & $Exe -L $NS @args 2>&1 }
function One { ((Q @args) -join '').Trim() }
function Opt($s, $name) { One show -gv -t "=$s" $name }
function WaitFor([scriptblock]$cond, [int]$ms = 6000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $ms) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 100 }
    return $false
}
function Pid($s) { One display -p -t "=$s" '#{pid}' }

Write-Host "`n=== #798: a hook's server wide write reaches every session ===" -ForegroundColor Cyan
try {
    foreach ($s in 'A', 'B', 'C') { Q new-session -d -s $s -x 100 -y 25 | Out-Null }
    $p = @('A', 'B', 'C' | ForEach-Object { Pid $_ })
    Check ($p[0] -and @($p | Select-Object -Unique).Count -eq 1) "A, B and C share one server" ($p -join ',')

    # 1. a global hook's set -g, fired in B
    Q set-hook -g after-new-window "set -g @hw_new yes" | Out-Null
    Q new-window -d -t '=B:3' | Out-Null
    Check (WaitFor { (Opt 'B' '@hw_new') -eq 'yes' }) "B, where the hook fired, has @hw_new" (Opt 'B' '@hw_new')
    foreach ($s in 'A', 'C') {
        Check (WaitFor { (Opt $s '@hw_new') -eq 'yes' }) "$s sees the hook's set -g @hw_new too (tmux: one global table)" (Opt $s '@hw_new')
    }

    # 2. a session hook (only on C) writing a global option
    Q set-hook -t '=C' after-split-window "set -g @hw_split from_C" | Out-Null
    Q split-window -d -t '=A:0' | Out-Null
    Start-Sleep -Milliseconds 600
    Check ((Opt 'A' '@hw_split') -notmatch 'from_C') "a split in A does not run C's session hook" (Opt 'A' '@hw_split')
    Q split-window -d -t '=C:0' | Out-Null
    foreach ($s in 'A', 'B', 'C') {
        Check (WaitFor { (Opt $s '@hw_split') -eq 'from_C' }) "${s}: C's session hook wrote the global @hw_split for the whole server" (Opt $s '@hw_split')
    }

    # 3. other kinds of server wide write from a hook: setenv -g, set-hook -g, bind
    Q set-hook -g after-rename-window "setenv -g HW_ENV fromhook ; set-hook -g after-select-window 'set -g @hw_chain yes' ; bind-key F9 display hwbound" | Out-Null
    Q rename-window -t '=B:0' hwren | Out-Null
    foreach ($s in 'A', 'C') {
        Check (WaitFor { ((Q show-environment -g -t "=$s" HW_ENV) -join '').Trim() -eq 'HW_ENV=fromhook' }) "${s}: the hook's setenv -g arrived" ((Q show-environment -g -t "=$s" HW_ENV) -join '')
        Check (WaitFor { ((Q show-hooks -g -t "=$s") -join "`n") -match "after-select-window.*@hw_chain" }) "${s}: the hook's set-hook -g arrived" ""
    }
    Q select-window -t '=A:0' | Out-Null
    Q select-window -t '=A:1' | Out-Null
    Check (WaitFor { (Opt 'C' '@hw_chain') -eq 'yes' }) "the hook the hook set fires in A and its write reaches C" (Opt 'C' '@hw_chain')

    # 4. a session made later gets the hook writes (replay)
    Q new-session -d -s D -x 100 -y 25 | Out-Null
    Check (WaitFor { (Opt 'D' '@hw_new') -eq 'yes' -and (Opt 'D' '@hw_split') -eq 'from_C' }) "a new session D has the hooks' writes" "$(Opt 'D' '@hw_new') $(Opt 'D' '@hw_split')"
    Check ((Opt 'D' '@hw_new') -eq 'yes') "D's own new session did not undo them" (Opt 'D' '@hw_new')

    # 5. a value set by hook in one session and then by the CLI: last write wins everywhere
    Q set -g '@hw_new' cli | Out-Null
    Check (WaitFor { @('A', 'B', 'C', 'D' | Where-Object { (Opt $_ '@hw_new') -ne 'cli' }).Count -eq 0 }) "a CLI set -g after the hook's wins in every session" (@('A', 'B', 'C', 'D' | ForEach-Object { "$_=$(Opt $_ '@hw_new')" }) -join ' ')
    Q new-window -d -t '=A:5' | Out-Null
    Check (WaitFor { @('A', 'B', 'C', 'D' | Where-Object { (Opt $_ '@hw_new') -ne 'yes' }).Count -eq 0 }) "and the hook firing again in A sets it back everywhere" (@('A', 'B', 'C', 'D' | ForEach-Object { "$_=$(Opt $_ '@hw_new')" }) -join ' ')

    # 6. a hook of rename-session: the renamed session gets the append once
    #    per firing, as every other session does (the write is not sent back
    #    to the session itself under its old name)
    Q set-hook -g after-rename-session "set -ga @hw_ren x" | Out-Null
    Q rename-session -t '=A' A2 | Out-Null
    Check (WaitFor { (Opt 'B' '@hw_ren') -ne '' -and (Opt 'B' '@hw_ren') -notmatch 'invalid' }) "B got the rename hook's append" (Opt 'B' '@hw_ren')
    Start-Sleep -Milliseconds 800
    $r2 = Opt 'A2' '@hw_ren'; $rb = Opt 'B' '@hw_ren'
    Check ($r2 -eq $rb -and $r2 -match '^x{1,2}$') "the renamed session has the same value as B, not a doubled one" "A2='$r2' B='$rb'"
    Q rename-session -t '=A2' A | Out-Null

    # 7. the server is healthy: no storm of deliveries, every session answers
    $p2 = @('A', 'B', 'C', 'D' | ForEach-Object { Pid $_ })
    Check (@($p2 | Select-Object -Unique).Count -eq 1 -and $p2[0] -eq $p[0]) "the same single server still answers for A, B, C and D" ($p2 -join ',')
} finally {
    Q kill-server | Out-Null
    Start-Sleep -Milliseconds 600
    foreach ($k in $saved.Keys) {
        if ($null -eq $saved[$k]) { Remove-Item "Env:\$k" -EA SilentlyContinue } else { Set-Item "Env:\$k" $saved[$k] }
    }
    Remove-Item -Recurse -Force $data -EA SilentlyContinue
}

Write-Host "`n=== Results ===" -ForegroundColor Cyan
Write-Host "  Passed: $($script:Passed)"
Write-Host "  Failed: $($script:Failed)"
exit $script:Failed
