# Issue #1157: #{pane_pipe} was hardcoded to "0", so a script (or a status
# line) could not tell whether a pane was being piped.
#
# Measured on master 05764f18: display-message -p '#{pane_pipe}' and
# list-panes -F '#{pane_pipe}' printed 0 before, during and after
# `pipe-pane -o`. tmux (format.c format_cb_pane_pipe) prints 1 while the pane
# has a pipe and 0 otherwise; #{pane_pipe_pid} is the pipe command's pid.
#
# Cases:
#   1. no pipe                                  -> 0, pane_pipe_pid empty
#   2. pipe-pane -o 'cat > file' (in process)   -> 1 in display -p, list-panes -F,
#      a #{?pane_pipe,...} conditional and the status-left expansion
#   3. pipe-pane -o again (toggle off)          -> 0
#   4. pipe-pane -o '<shell sink>'              -> 1, pane_pipe_pid is a live process
#   5. a second pane in the same window         -> 0 while the first is piped
#   6. control mode (-CC) display-message -p    -> 1
#   7. pipe-pane with no command (stop)         -> 0
#   8. a sink command that exits on its own     -> back to 0
#
# Isolation: own -L namespace and PSMUX_DATA_DIR; honours PSMUX_TEST_BIN.
$ErrorActionPreference = 'Continue'
$env:PSMUX_RUN_NOPAUSE = '1'
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$script:Passed = 0; $script:Failed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Passed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Failed++ }
foreach ($v in 'PSMUX_SESSION','PSMUX_SESSION_NAME','PSMUX_PANE','TMUX','TMUX_PANE','PSMUX','SHELL') { Remove-Item "env:$v" -EA SilentlyContinue }

$origData = $env:PSMUX_DATA_DIR
$tag = [Guid]::NewGuid().ToString('N').Substring(0, 8)
$work = Join-Path $env:TEMP "psmux-i1157-$tag"
New-Item -ItemType Directory -Force $work | Out-Null
$env:PSMUX_DATA_DIR = Join-Path $work 'data'
New-Item -ItemType Directory -Force $env:PSMUX_DATA_DIR | Out-Null
$NS = "i1157$tag"

function Fmt([string]$target, [string]$f) { (& $PSMUX -L $NS display-message -p -t $target $f 2>&1 | Out-String).Trim() }
function Expect([string]$label, [string]$got, [string]$want) {
    if ($got -ceq $want) { Write-Pass "${label}: [$got]" } else { Write-Fail "${label}: [$got], want [$want]" }
}
function Wait-Value([string]$target, [string]$f, [string]$want, [int]$ms = 6000) {
    $deadline = (Get-Date).AddMilliseconds($ms)
    do { $v = Fmt $target $f; if ($v -ceq $want) { return $v }; Start-Sleep -Milliseconds 200 } while ((Get-Date) -lt $deadline)
    return $v
}

try {
    & $PSMUX -L $NS new-session -d -s s -x 120 -y 30
    for ($i = 0; $i -lt 60; $i++) { & $PSMUX -L $NS has-session -t s 2>$null; if ($LASTEXITCODE -eq 0) { break }; Start-Sleep -Milliseconds 250 }
    Start-Sleep -Seconds 2
    $p0 = (Fmt 's' '#{pane_id}')
    & $PSMUX -L $NS split-window -d -t $p0
    Start-Sleep -Seconds 1
    $p1 = ((& $PSMUX -L $NS list-panes -t s -F '#{pane_id}') | Where-Object { $_ -ne $p0 } | Select-Object -First 1)
    & $PSMUX -L $NS set-option -g status-left '#{?pane_pipe,PIPED,plain}'

    Write-Host "`n=== #1157 #{pane_pipe} follows pipe-pane ===" -ForegroundColor Cyan
    Expect '1 no pipe: pane_pipe' (Fmt $p0 '#{pane_pipe}') '0'
    Expect '1 no pipe: pane_pipe_pid' (Fmt $p0 '[#{pane_pipe_pid}]') '[]'

    $f1 = Join-Path $work 'cat_sink.txt'
    & $PSMUX -L $NS pipe-pane -o -t $p0 "cat > '$f1'"
    Expect '2 cat > file: pipe-pane exit' "$LASTEXITCODE" '0'
    Expect '2 cat > file: display -p' (Wait-Value $p0 '#{pane_pipe}' '1') '1'
    $lp = ((& $PSMUX -L $NS list-panes -t s -F '#{pane_id}=#{pane_pipe}') -join ' ')
    Expect '2 cat > file: list-panes -F' $lp "$p0=1 $p1=0"
    Expect '2 cat > file: conditional' (Fmt $p0 '#{?pane_pipe,piped,plain}') 'piped'
    Expect '2 cat > file: status-left expansion' (Fmt $p0 '#{E:status-left}') 'PIPED'
    Expect '5 the other pane is not piped' (Fmt $p1 '#{pane_pipe}') '0'
    & $PSMUX -L $NS send-keys -t $p0 'echo marker-i1157' Enter
    Start-Sleep -Seconds 2
    if ((Test-Path $f1) -and ((Get-Content $f1 -Raw) -match 'marker-i1157')) { Write-Pass '2 the pipe really carries the pane output' }
    else { Write-Fail '2 the pipe file did not receive the pane output' }

    & $PSMUX -L $NS pipe-pane -o -t $p0 "cat > '$f1'"
    Expect '3 toggled off with -o' (Wait-Value $p0 '#{pane_pipe}' '0') '0'

    $f2 = Join-Path $work 'shell_sink.txt'
    & $PSMUX -L $NS pipe-pane -t $p0 "findstr `"^`" > `"$f2`""
    Expect '4 shell sink: pane_pipe' (Wait-Value $p0 '#{pane_pipe}' '1') '1'
    $ppid_ = Fmt $p0 '#{pane_pipe_pid}'
    if ($ppid_ -match '^\d+$' -and (Get-Process -Id ([int]$ppid_) -EA SilentlyContinue)) { Write-Pass "4 shell sink: pane_pipe_pid $ppid_ is a live process" }
    else { Write-Fail "4 shell sink: pane_pipe_pid [$ppid_] is not a live process" }

    # 6. control mode
    $psi = [System.Diagnostics.ProcessStartInfo]::new($PSMUX, "-L $NS -CC attach -t s")
    $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
    $psi.RedirectStandardInput = $true; $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
    $cc = [System.Diagnostics.Process]::Start($psi)
    $ccOut = [System.IO.MemoryStream]::new()
    $copy = $cc.StandardOutput.BaseStream.CopyToAsync($ccOut)
    Start-Sleep -Seconds 2
    $cc.StandardInput.Write("display-message -p -t $p0 'CC1157=#{pane_pipe}'`n"); $cc.StandardInput.Flush()
    $seen = $false
    for ($i = 0; $i -lt 40 -and -not $seen; $i++) { Start-Sleep -Milliseconds 150; $seen = [Text.Encoding]::UTF8.GetString($ccOut.ToArray()) -match 'CC1157=1' }
    if ($seen) { Write-Pass '6 control mode display -p reports 1' }
    else { Write-Fail "6 control mode did not report CC1157=1: $(([Text.Encoding]::UTF8.GetString($ccOut.ToArray()) -split "`n" | Select-String CC1157) -join ' | ')" }
    try { $cc.StandardInput.Close() } catch {}
    if (-not $cc.WaitForExit(3000)) { try { $cc.Kill() } catch {} }

    & $PSMUX -L $NS pipe-pane -t $p0
    Expect '7 stopped with a bare pipe-pane' (Wait-Value $p0 '#{pane_pipe}' '0') '0'
    Expect '7 pane_pipe_pid empty again' (Fmt $p0 '[#{pane_pipe_pid}]') '[]'

    & $PSMUX -L $NS pipe-pane -t $p1 'exit 0'
    Expect '8 a sink that exits on its own drops back to 0' (Wait-Value $p1 '#{pane_pipe}' '0' 8000) '0'
} finally {
    & $PSMUX -L $NS kill-server 2>&1 | Out-Null
    $env:PSMUX_DATA_DIR = $origData
    Start-Sleep -Milliseconds 500
    Remove-Item -Recurse -Force $work -EA SilentlyContinue
}
Write-Host "`nResults: $script:Passed passed, $script:Failed failed"
if ($script:Failed -gt 0) { exit 1 }
exit 0
