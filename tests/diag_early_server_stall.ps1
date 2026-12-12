# Diagnostic: does a freshly started server stall a client call for seconds?
# Seen once in a VM (r26): ~1.7 s after `new-session -d` one capture-pane took
# about 12 s and printed "no response from server (timed out)".
#
# Each iteration uses a new -L namespace (a cold start, nothing to claim),
# starts `new-session -d` the way many suites do (Start-Process), then runs
# capture-pane every 100 ms for -Seconds, timing every call, and kills that
# namespace's server. Every call goes to calls.csv; slow calls are printed with
# the phase they happened in: port file present, prompt drawn yet, how many
# psmux processes were alive.
#
# Usage: diag_early_server_stall.ps1 [-Iterations 20] [-Seconds 20] [-SlowMs 1000]
param([int]$Iterations = 20, [int]$Seconds = 20, [int]$SlowMs = 1000, [string]$OutDir = $PSScriptRoot)
$ErrorActionPreference = 'Continue'
$PSMUX = if ($env:PSMUX_VMFARM_BIN) { "$env:PSMUX_VMFARM_BIN\psmux.exe" } elseif ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
foreach ($v in 'PSMUX_SESSION','PSMUX_SESSION_NAME','PSMUX_PANE','TMUX','TMUX_PANE','PSMUX') { Remove-Item "env:$v" -EA SilentlyContinue }
$dataDir = if ($env:PSMUX_DATA_DIR) { $env:PSMUX_DATA_DIR } else { Join-Path $env:USERPROFILE '.psmux' }
Write-Host "psmux: $PSMUX  $(& $PSMUX -V)  data: $dataDir"
$csv = Join-Path $OutDir 'calls.csv'
'iter,ns,t_ms,dur_ms,exit,port,prompt,procs,first' | Set-Content $csv
$tag = [Guid]::NewGuid().ToString('N').Substring(0, 6)
$slow = @()
$itSummary = @()
foreach ($it in 1..$Iterations) {
    $ns = "st$tag$it"
    $sw = [Diagnostics.Stopwatch]::StartNew()
    Start-Process -FilePath $PSMUX -ArgumentList '-L', $ns, 'new-session', '-d', '-s', 'copytest' -WindowStyle Hidden
    $promptAt = $null; $maxDur = 0; $n = 0
    while ($sw.Elapsed.TotalSeconds -lt $Seconds) {
        $port = @(Get-ChildItem $dataDir -Filter "$ns*.port" -EA SilentlyContinue).Count
        $t0 = $sw.ElapsedMilliseconds
        $c = [Diagnostics.Stopwatch]::StartNew()
        $out = & $PSMUX -L $ns capture-pane -p -t copytest 2>&1
        $code = $LASTEXITCODE
        $d = $c.ElapsedMilliseconds
        $s = ($out | Out-String)
        $prompt = $s -match 'PS '
        if ($prompt -and $null -eq $promptAt) { $promptAt = $t0 }
        $first = "$(($out | Where-Object { "$_".Trim() } | Select-Object -First 1))" -replace ',', ';'
        $procs = @(Get-Process psmux -EA SilentlyContinue).Count
        "$it,$ns,$t0,$d,$code,$port,$prompt,$procs,$first" | Add-Content $csv
        $n++
        if ($d -gt $maxDur) { $maxDur = $d }
        if ($d -ge $SlowMs) {
            $line = "SLOW iter=$it t=${t0}ms dur=${d}ms exit=$code portfile=$port prompt_seen_before=$([bool]$promptAt) procs=$procs out=[$first]"
            Write-Host $line -ForegroundColor Red
            $slow += $line
        }
        Start-Sleep -Milliseconds 100
    }
    & $PSMUX -L $ns kill-server 2>&1 | Out-Null
    $itSummary += "iter $it calls=$n max=${maxDur}ms prompt_at=$promptAt"
    Write-Host $itSummary[-1]
    Start-Sleep -Milliseconds 500
}
Write-Host "`n===== SUMMARY ====="
Write-Host "iterations=$Iterations slow_calls(>=${SlowMs}ms)=$($slow.Count) iterations_with_slow=$(@($slow | ForEach-Object { ($_ -split ' ')[1] } | Select-Object -Unique).Count)"
$slow | ForEach-Object { Write-Host $_ }
exit 0
