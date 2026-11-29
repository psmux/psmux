# A command whose own after- hook ends its session still gets its reply.
#
# `set-hook -t G after-split-window 'kill-session -t =G'` then
# `split-window -t G`: tmux runs split-window, answers its client, then runs
# the hook (cmdq_insert_hook, cmd-queue.c), and the client exits 0 although
# the session is gone. psmux answered too, but its server exits with the
# session, and process exit tore down the one-shot connection that was still
# closing: the CLI read a reset after the OK ack and printed
#   psmux: no reply from server (the connection was reset after it answered: ...)
# at exit 1, in 7 of 15 tries (3 of 15 with a plain `kill-session`). Every
# server exit now lets answered one-shot connections finish their close.
#
# Own -L namespace and PSMUX_DATA_DIR; cleanup with -L <ns> kill-server.

param([int]$Rounds = 12)
$ErrorActionPreference = "Continue"
$script:Pass = 0; $script:Fail = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Pass++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Fail++ }

$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$work = Join-Path $env:TEMP "psmux_hkr_$PID"
New-Item -ItemType Directory -Force $work | Out-Null
$env:PSMUX_DATA_DIR = Join-Path $work "data"; New-Item -ItemType Directory -Force $env:PSMUX_DATA_DIR | Out-Null
$env:PSMUX_CONFIG_FILE = Join-Path $work "empty.conf"; Set-Content $env:PSMUX_CONFIG_FILE ""
foreach ($v in 'PSMUX_SESSION','PSMUX_SESSION_NAME','PSMUX_PANE','TMUX','TMUX_PANE','PSMUX_SERVER_MODE') { Remove-Item "env:$v" -EA SilentlyContinue }
$NS = "hkr_$PID"
Write-Host "=== a command whose own hook ends its session gets its reply ===" -ForegroundColor Cyan
Write-Host "psmux: $PSMUX ($(& $PSMUX -V | Select-Object -Last 1))"

& $PSMUX -L $NS new-session -d -s D 2>&1 | Out-Null
foreach ($hook in 'kill-session -t =G', 'kill-session') {
    $bad = @()
    for ($i = 0; $i -lt $Rounds; $i++) {
        & $PSMUX -L $NS new-session -d -s G 2>&1 | Out-Null
        for ($w = 0; $w -lt 40; $w++) { & $PSMUX -L $NS has-session -t G 2>$null; if ($LASTEXITCODE -eq 0) { break }; Start-Sleep -Milliseconds 200 }
        & $PSMUX -L $NS set-hook -t G after-split-window $hook 2>&1 | Out-Null
        $out = (& $PSMUX -L $NS split-window -t G 2>&1 | Out-String).Trim()
        $rc = $LASTEXITCODE
        if ($rc -ne 0) { $bad += "round $i rc=$rc [$out]" }
        $sw = [Diagnostics.Stopwatch]::StartNew()
        while ($sw.ElapsedMilliseconds -lt 5000) { & $PSMUX -L $NS has-session -t G 2>$null; if ($LASTEXITCODE -ne 0) { break }; Start-Sleep -Milliseconds 100 }
        & $PSMUX -L $NS kill-session -t G 2>&1 | Out-Null
    }
    if ($bad.Count -eq 0) { Write-Pass "hook '$hook': split-window exited 0 in all $Rounds rounds" }
    else { Write-Fail "hook '$hook': $($bad.Count) of $Rounds rounds failed: $($bad[0])" }
}
& $PSMUX -L $NS has-session -t D 2>$null
if ($LASTEXITCODE -eq 0) { Write-Pass "the other session D is still alive" } else { Write-Fail "session D is gone" }

& $PSMUX -L $NS kill-server 2>&1 | Out-Null
Remove-Item -Recurse -Force $work -EA SilentlyContinue
Write-Host "`nPASS: $script:Pass  FAIL: $script:Fail"
exit $script:Fail
